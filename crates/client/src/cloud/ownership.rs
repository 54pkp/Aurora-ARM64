//! A pending item is an intent to send one version, not authority over
//! whatever a shared save directory happens to contain on the next login.
use super::{Plan, Storage, Target, hex, load_snapshot};
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use super::hash_local;
use crate::offline;
use model::AppId;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

pub(crate) const PAUSED: &str = "Cloud upload paused. The account or save version could not be confirmed. Review the files in Steam Cloud settings.";
pub(crate) const QUEUE_ERROR: &str = "Could not verify the pending cloud save record. Automatic upload was stopped.";
pub(crate) const LOCAL_ONLY: &str = "There is no cloud copy of this file. No files were deleted. Review the local save before uploading.";

pub(super) fn pause(mut report: model::CloudReport, reason: &str) -> model::CloudReport {
    // A partial scan cannot be the basis of a user choice. Reuse the
    // existing session-side hold so retries stop after one useful notice.
    report.review_changed = true;
    report.conflicts.clear();
    report.errors.push((String::new(), reason.into()));
    report
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileVersion {
    sha: String,
    bytes: u64,
    base: Option<String>,
    // A pre-existing, unchanged file in a shared folder is not evidence
    // that this account created it. It must not become a new upload.
    authorized: bool,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    version: u8,
    owner: u64,
    app: AppId,
    scope: String,
    // A digest of the pair (cloud name, resolved local path). No file
    // names, save bytes, login credentials or raw filesystem roots here.
    files: BTreeMap<String, FileVersion>,
}

fn digest(parts: &[&[u8]]) -> String {
    let mut h = Sha1::new();
    for part in parts {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    hex(&h.finalize())
}

fn key(name: &str, path: &Path) -> String {
    digest(&[name.as_bytes(), path.as_os_str().as_encoded_bytes()])
}

pub(super) fn scope(t: &Target, storage: &Storage) -> Result<String, &'static str> {
    let mut parts = vec![t.steam_id.to_le_bytes().to_vec(), t.app_id.to_le_bytes().to_vec()];
    for (path, meta) in &storage.0 {
        parts.push(path.as_os_str().as_encoded_bytes().to_vec());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            parts.push(meta.dev().to_le_bytes().to_vec());
            parts.push(meta.ino().to_le_bytes().to_vec());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            parts.push(meta.creation_time().to_le_bytes().to_vec());
        }
        #[cfg(not(any(unix, windows)))]
        let _ = meta;
    }
    parts.push(vec![u8::from(t.steam_root.is_some()), u8::from(t.prefix_user.is_some())]);
    parts.push(serde_json::to_vec(&t.config.as_ref().map(|c| (&c.save_files, &c.root_overrides))).map_err(|_| PAUSED)?);
    Ok(digest(&parts.iter().map(Vec::as_slice).collect::<Vec<_>>()))
}

/// Check even the manual path before its first listing or file scan. A queued
/// proof cannot be reinterpreted under another login with the same account
/// number, or for another title. No-account/zero-app calls never transfer.
pub(super) fn validate_claim_identity(owner: u64, app: AppId, claim: &offline::Claim) -> Result<(), &'static str> {
    if owner == 0 || app == 0 || matches!(claim, offline::Claim::Verified(p) if !p.belongs(owner, app)) {
        return Err(PAUSED);
    }
    Ok(())
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Proof {
    pub(crate) fn belongs(&self, owner: u64, app: AppId) -> bool {
        owner != 0 && app != 0 && self.version == 1 && self.owner == owner && self.app == app
            && valid_sha(&self.scope) && self.files.iter().all(|(key, f)| {
                valid_sha(key) && valid_sha(&f.sha) && f.base.as_deref().is_none_or(valid_sha)
            })
    }

    // A quota-only title can finish offline without creating any API
    // files. An empty proof is specific to this login, title and volume.
    pub(super) fn confirms_empty(&self, owner: u64, app: AppId, scope: &str) -> bool {
        self.files.is_empty() && self.belongs(owner, app) && self.scope == scope
    }

    // A surviving slot cannot stand in for a missing pending save. Only use
    // paths from the local scan, before remote-only destinations are added.
    pub(super) fn pending_slots_present(&self, local: &BTreeMap<String, std::path::PathBuf>) -> bool {
        let mut required: std::collections::BTreeSet<_> = self.files.iter()
            .filter_map(|(k, v)| v.authorized.then_some(k.as_str())).collect();
        for (name, path) in local {
            if required.is_empty() { break; }
            required.remove(key(name, path).as_str());
        }
        required.is_empty()
    }

    // Equal local/cloud copies do not prove that the queued version
    // arrived. Another user can restore the old bytes on the same volume.
    // Require an exact match for every pending slot not shown for review.
    pub(super) fn unreviewed_slot_matches(
        &self, scope: &str, name: &str, path: &Path, sha: Option<&str>, bytes: u64,
    ) -> bool {
        valid_sha(scope) && self.files.get(&key(name, path)).is_none_or(|file| {
            !file.authorized || (sha == Some(file.sha.as_str()) && bytes == file.bytes)
        })
    }

    fn same_files(&self, observed: &Self) -> bool {
        self.belongs(observed.owner, observed.app) && self.scope == observed.scope
            && self.files.len() == observed.files.len()
            && self.files.iter().all(|(k, v)| observed.files.get(k).is_some_and(|n| n.sha == v.sha && n.bytes == v.bytes && n.base == v.base))
    }

    fn authorize(&mut self, before: &Self, prior: Option<&Self>) -> Result<(), &'static str> {
        if !self.belongs(before.owner, before.app) || !before.belongs(self.owner, self.app)
            || self.scope != before.scope
            || prior.is_some_and(|p| !p.same_files(before))
        {
            return Err(PAUSED);
        }
        for (k, v) in &mut self.files {
            let start = before.files.get(k);
            let changed = start.is_none_or(|old| old.sha != v.sha || old.bytes != v.bytes);
            let previous = prior.and_then(|p| p.files.get(k));
            // A change to another account's pre-existing unverified file
            // is ambiguous. A new slot or this account's verified starting
            // bytes are the permitted baselines for a first local change.
            let known_start = match start {
                Some(old) => old.base.as_ref() == Some(&old.sha) && old.base == v.base,
                None => v.base.is_none(),
            };
            v.authorized = (changed && known_start) || previous.is_some_and(|old| old.authorized);
            // Preserve the last confirmed base across repeated offline runs.
            if let Some(old) = previous {
                v.base.clone_from(&old.base);
            }
        }
        // Deletions cannot authorize a remote delete or retire an old retry.
        if prior.is_some_and(|p| p.files.keys().any(|k| !self.files.contains_key(k))) {
            return Err(PAUSED);
        }
        Ok(())
    }
}

// Save locations may be mounted separately under an unchanged library,
// Proton prefix or Steam userdata root. A newly visible foreign slot must
// not be credited to a run that started with an empty directory there.
// Keep these observations in memory only: first-run folder creation must
// not change the persistent identity of an otherwise valid queue record.
fn watch_folders(t: &Target) -> Result<Storage, &'static str> {
    let mut watched = Vec::new();
    if !cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return Ok(Storage(watched));
    }
    let mut dirs = std::collections::BTreeSet::from([t.remote_dir()]);
    for rule in t.config.iter().flat_map(|c| &c.save_files) {
        let Some((base, sub)) = t.rule_local_base_and_sub(rule) else { continue };
        dirs.insert(base.clone());
        // scan_folder skips a missing intermediate component. We still
        // need the closest existing parent for first-run mount checks.
        if let Some(parts) = super::safe_rel_segments(&sub) {
            let mut dir = base;
            for part in parts {
                if !super::scan_directory(&dir, true).map_err(|_| PAUSED)? {
                    break;
                }
                dir.push(part);
            }
            dirs.insert(dir);
        }
    }
    // Absent first-run folders inherit their nearest existing directory.
    // A new submount must never make old saves look newly created.
    for dir in dirs {
        for existing in dir.ancestors() {
            let meta = match std::fs::symlink_metadata(existing) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                other => other.map_err(|_| PAUSED)?,
            };
            if !super::is_symlink_or_reparse(&meta) && meta.is_dir() {
                watched.push((existing.to_owned(), meta));
            }
            break;
        }
    }
    Ok(Storage(watched))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn save_mount(path: &Path) -> Result<u64, &'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW).open(path).map_err(|_| PAUSED)?;
    file_mount(&file)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn file_mount(file: &std::fs::File) -> Result<u64, &'static str> {
    use std::os::fd::AsRawFd;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(|_| PAUSED)?;
    info.lines().find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v != 0).ok_or(PAUSED)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn new_slot_mount<'a>(
    roots: impl Iterator<Item = &'a Path>, path: &Path, mount: impl Fn(&Path) -> Result<u64, &'static str>,
) -> Result<(), &'static str> {
    let base = roots.filter(|root| path.starts_with(root)).max_by_key(|p| p.components().count()).ok_or(PAUSED)?;
    if mount(base)? == mount(path)? { Ok(()) } else { Err(PAUSED) }
}

// Replacing the regular file is normal for atomic saves. Replacing its
// mount is not. A pre-existing submount is allowed if it stayed put.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn check_slot_mount<'a>(
    previous: Option<u64>, current: u64, roots: impl Iterator<Item = &'a Path>, path: &Path,
    mount: impl Fn(&Path) -> Result<u64, &'static str>,
) -> Result<(), &'static str> {
    match previous {
        Some(id) if id == current => Ok(()),
        Some(_) => Err(PAUSED),
        None => new_slot_mount(roots, path, |p| if p == path { Ok(current) } else { mount(p) }),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type Stamp = (u64, u64, u64, i64, i64);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn stamp(m: std::fs::Metadata) -> Result<Stamp, &'static str> {
    use std::os::unix::fs::MetadataExt;
    if !m.is_file() || m.nlink() != 1 {
        return Err(PAUSED);
    }
    Ok((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn hash_observed(
    path: &Path, check_mount: impl FnOnce(u64) -> Result<(), &'static str>,
) -> Result<(String, u64, Stamp), &'static str> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let original = stamp(std::fs::symlink_metadata(path).map_err(|_| PAUSED)?)?;
    let (_, _, length, _, _) = original;
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path).map_err(|_| PAUSED)?;
    if stamp(file.metadata().map_err(|_| PAUSED)?)? != original {
        return Err(PAUSED);
    }
    // Check the actual descriptor we hash, not a second open of its name.
    check_mount(file_mount(&file)?)?;
    let mut hasher = Sha1::new();
    let mut reader = (&file).take(length.saturating_add(1));
    let read = std::io::copy(&mut reader, &mut hasher).map_err(|_| PAUSED)?;
    if read != length || stamp(file.metadata().map_err(|_| PAUSED)?)? != original
        || stamp(std::fs::symlink_metadata(path).map_err(|_| PAUSED)?)? != original
    {
        return Err(PAUSED);
    }
    Ok((hex(&hasher.finalize()), read, original))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn verify_userdata(t: &Target) -> Result<(), &'static str> {
    // The API walk starts at remote. Also check the intermediate names
    // constructed by Target::remote_dir, which may redirect on the same mount.
    let remote = t.remote_dir();
    let root = t.steam_root.as_deref().or_else(|| remote.ancestors().nth(4)).ok_or(PAUSED)?;
    let mut dir = root.to_path_buf();
    for part in remote.strip_prefix(root).map_err(|_| PAUSED)? {
        dir.push(part);
        if !super::scan_directory(&dir, false).map_err(|_| PAUSED)? {
            return Err(PAUSED);
        }
    }
    Ok(())
}

// Mount IDs are meaningful for this run only, never after reboot.
struct Observation {
    proof: Proof,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mounts: BTreeMap<String, u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    parents: Storage,
}

fn capture(
    t: &Target, roots: &Storage, folders: &Storage, before: Option<&Observation>,
) -> Result<Observation, &'static str> {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = before;
    roots.verify().map_err(|_| PAUSED)?;
    folders.verify().map_err(|_| PAUSED)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(start) = before {
        start.parents.verify().map_err(|_| PAUSED)?;
    }
    let mut files = BTreeMap::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (mut mounts, mut observed) = (BTreeMap::new(), Vec::new());
    let snapshot = load_snapshot(t).map_err(|_| QUEUE_ERROR)?;
    let local = t.scan_local().map_err(|_| PAUSED)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut parents = Storage(Vec::new());
    // Recursive rules may cover an active profile directory below the
    // rule root. Keep it separate: finding existing files there cannot
    // grant permission to claim new submounts.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if before.is_none() {
        let mut seen = std::collections::BTreeSet::new();
        for file in local.values() {
            let dir = file.parent().ok_or(PAUSED)?;
            if seen.insert(dir) {
                let meta = std::fs::symlink_metadata(dir).map_err(|_| PAUSED)?;
                if !meta.is_dir() || super::is_symlink_or_reparse(&meta) {
                    return Err(PAUSED);
                }
                parents.0.push((dir.to_path_buf(), meta));
            }
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let api = {
        let remote = t.remote_dir();
        local.values().any(|path| path.starts_with(&remote))
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if api {
        verify_userdata(t)?;
    }
    for (name, path) in local {
        let slot = key(&name, &path);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (sha, bytes, original) = hash_observed(&path, |id| {
            if let Some(start) = before {
                let dirs = folders.0.iter().map(|(dir, _)| dir.as_path());
                check_slot_mount(start.mounts.get(&slot).copied(), id, dirs, &path, save_mount)?;
            } else {
                mounts.insert(slot.clone(), id);
            }
            Ok(())
        })?;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (sha, bytes) = hash_local(&path).map_err(|_| PAUSED)?;
        let base = snapshot.verified(t, &name);
        if files.insert(slot, FileVersion { sha, bytes, base, authorized: false }).is_some() {
            return Err(PAUSED);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        observed.push((path, original));
    }
    // Reading a later slot can take long enough for an earlier save to
    // be replaced. Never publish a mixed-generation retry in that case.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for (path, original) in observed {
        if stamp(std::fs::symlink_metadata(&path).map_err(|_| PAUSED)?)? != original {
            return Err(PAUSED);
        }
    }
    roots.verify().map_err(|_| PAUSED)?;
    folders.verify().map_err(|_| PAUSED)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if api {
        verify_userdata(t)?;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    before.map_or(&parents, |b| &b.parents).verify().map_err(|_| PAUSED)?;
    Ok(Observation {
        proof: Proof { version: 1, owner: t.steam_id, app: t.app_id, scope: scope(t, roots)?, files },
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        mounts,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        parents,
    })
}

// Keep only this login's start observation in memory. No deferred task
// may bind content after the player switches to a different account.
pub(crate) struct Run {
    target: Target,
    roots: Storage,
    folders: Storage,
    before: Observation,
    prior: Option<Proof>,
}

impl Run {
    pub(crate) async fn begin(target: Target) -> Option<Self> {
        if target.steam_id == 0 || target.app_id == 0 || !supports_cloud(target.config.as_ref()) {
            return None;
        }
        tokio::task::spawn_blocking(move || {
            let prior = offline::pending_proof(target.steam_id, target.app_id, &target.install_dir).ok()?;
            let roots = Storage::capture(&target).ok()?;
            let folders = watch_folders(&target).ok()?;
            let before = capture(&target, &roots, &folders, None).ok()?;
            if prior.as_ref().is_some_and(|p| !p.same_files(&before.proof)) {
                return None;
            }
            Some(Self { target, roots, folders, before, prior })
        }).await.ok().flatten()
    }

    pub(crate) async fn finish(self, owner: u64, app: AppId, dir: &Path) -> Result<(), &'static str> {
        if !self.before.proof.belongs(owner, app) || self.target.install_dir != dir {
            return Err(PAUSED);
        }
        let (prior, after) = tokio::task::spawn_blocking(move || {
            let mut after = capture(&self.target, &self.roots, &self.folders, Some(&self.before))?.proof;
            after.authorize(&self.before.proof, self.prior.as_ref())?;
            Ok::<_, &'static str>((self.prior, after))
        }).await.map_err(|_| PAUSED)??;
        // Queue publication is in the session loop, never in a detached task.
        offline::stage_pending(owner, app, dir, prior.as_ref(), after)
    }
}

// Compare the entire local scan before permitting even one transfer.
// read_for_upload rehashes the immutable bytes handed to the transport.
pub(super) struct Check {
    pending: Option<Proof>,
    present: usize,
}

impl Check {
    pub(super) fn new(t: &Target, storage: &Storage, pending: Option<Proof>) -> Result<Self, &'static str> {
        if let Some(p) = &pending
            && (!p.belongs(t.steam_id, t.app_id) || p.scope != scope(t, storage)?)
        {
            return Err(PAUSED);
        }
        Ok(Self { pending, present: 0 })
    }

    pub(super) fn observe(
        &mut self, name: &str, path: &Path, local: Option<&str>, size: u64, remote: Option<&str>, plan: Plan,
    ) -> Result<(), &'static str> {
        let Some(p) = &self.pending else { return Ok(()) };
        let Some(sha) = local else { return Ok(()) };
        let Some(v) = p.files.get(&key(name, path)) else { return Err(PAUSED) };
        if v.sha != sha || v.bytes != size || (matches!(plan, Plan::Upload)
            && (!v.authorized || v.base.as_deref() != remote))
            || (v.authorized && matches!(plan, Plan::Skip | Plan::Download))
        {
            return Err(PAUSED);
        }
        self.present += 1;
        Ok(())
    }

    pub(super) fn complete(&self) -> bool {
        self.pending.as_ref().is_none_or(|p| self.present == p.files.len())
    }
}

/// Whether the game's Steam app metadata declares Steam Cloud support
/// (either a positive cloud quota/file limit or at least one Auto-Cloud rule).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn supports_cloud(config: Option<&model::CloudConfig>) -> bool {
    config.is_some_and(|cfg| cfg.quota > 0 || cfg.max_files > 0 || !cfg.save_files.is_empty())
}

/// Which client owns Steam Cloud sync authority for a game launch.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncAuthority {
    /// Aurora is the sole active launcher and owns pre/post-launch cloud sync.
    Aurora,
    /// Official Steam client handles this launch via approved handoff and is
    /// the sole cloud sync authority.
    OfficialSteamHandoff,
}

/// Why Aurora skipped automatic cloud sync without raising conflicts or prompts.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkipReason {
    /// Global Steam Cloud setting is disabled for the active account.
    GlobalDisabled,
    /// Per-game Steam Cloud setting is disabled for this app.
    AppDisabled,
    /// The app does not support Steam Cloud (no quota, file cap, or save rules).
    UnsupportedByApp,
    /// Official Steam client is the single cloud authority for this handoff launch.
    OfficialSteamAuthority,
    /// Account or app identity is missing or does not match the active login.
    InvalidIdentity,
    /// Another Aurora cloud sync is already active for this app.
    AuroraSyncInProgress,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SkipReason {
    /// Disabled, unsupported, handoff-owned, and duplicate in-flight skips are
    /// silent so Aurora never raises false conflict prompts or notification spam.
    pub(crate) fn is_quiet(self) -> bool {
        matches!(
            self,
            Self::GlobalDisabled
                | Self::AppDisabled
                | Self::UnsupportedByApp
                | Self::OfficialSteamAuthority
                | Self::AuroraSyncInProgress
        )
    }
}

/// Live single-owner sync lease held by an in-flight Aurora cloud sync.
/// Revoked immediately if official Steam handoff takes over, cloud sync is
/// disabled globally or per-game, or the active account changes.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) struct SyncLease {
    owner: u64,
    app_id: AppId,
    token: Weak<()>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SyncLease {
    pub(crate) fn is_valid(&self) -> bool {
        self.token.strong_count() > 0
    }

    pub(crate) fn owner(&self) -> u64 {
        self.owner
    }

    pub(crate) fn app_id(&self) -> AppId {
        self.app_id
    }
}

/// Result of evaluating Aurora's cloud sync scope and single-authority guard.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeDecision {
    /// Aurora is the sole cloud authority and sync is enabled for this title.
    AllowAurora,
    /// Aurora must stay quiet: no downloads, no uploads, no conflict prompts.
    Skip(SkipReason),
}

#[cfg_attr(not(test), allow(dead_code))]
impl ScopeDecision {
    pub(crate) fn allows_sync(self) -> bool {
        matches!(self, Self::AllowAurora)
    }
}

/// Enforces Steam Cloud sync scope (global/per-game toggles, app cloud support)
/// and single-authority handoff isolation so Aurora never races the official
/// Steam client or raises false conflicts for disabled/unsupported games.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) struct SyncScopeGuard {
    owner: u64,
    global_enabled: bool,
    disabled_apps: BTreeSet<AppId>,
    official_handoffs: BTreeSet<AppId>,
    active_aurora_syncs: BTreeMap<AppId, Arc<()>>,
    notified_skips: BTreeMap<AppId, SkipReason>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SyncScopeGuard {
    pub(crate) fn new(
        owner: u64,
        global_enabled: bool,
        disabled_apps: impl IntoIterator<Item = AppId>,
    ) -> Self {
        Self {
            owner,
            global_enabled,
            disabled_apps: disabled_apps.into_iter().collect(),
            official_handoffs: BTreeSet::new(),
            active_aurora_syncs: BTreeMap::new(),
            notified_skips: BTreeMap::new(),
        }
    }

    pub(crate) fn owner(&self) -> u64 {
        self.owner
    }

    /// Replace active account preferences and drop any previous account's handoff
    /// and Aurora sync leases.
    pub(crate) fn switch_account(
        &mut self,
        next_owner: u64,
        global_enabled: bool,
        disabled_apps: impl IntoIterator<Item = AppId>,
    ) {
        self.owner = next_owner;
        self.global_enabled = global_enabled;
        self.disabled_apps = disabled_apps.into_iter().collect();
        self.official_handoffs.clear();
        self.active_aurora_syncs.clear();
        self.notified_skips.clear();
    }

    pub(crate) fn set_global_enabled(&mut self, enabled: bool) {
        self.global_enabled = enabled;
        if !enabled {
            self.active_aurora_syncs.clear();
        } else {
            self.notified_skips
                .retain(|_, reason| *reason != SkipReason::GlobalDisabled);
        }
    }

    pub(crate) fn set_app_disabled(&mut self, app_id: AppId, disabled: bool) {
        if disabled {
            self.disabled_apps.insert(app_id);
            self.active_aurora_syncs.remove(&app_id);
        } else {
            self.disabled_apps.remove(&app_id);
            if self.notified_skips.get(&app_id) == Some(&SkipReason::AppDisabled) {
                self.notified_skips.remove(&app_id);
            }
        }
    }

    /// Grant single-authority cloud ownership to the official Steam client for this launch
    /// and immediately revoke any in-flight Aurora sync lease for the same app.
    pub(crate) fn begin_official_handoff(&mut self, app_id: AppId) {
        if app_id != 0 {
            self.official_handoffs.insert(app_id);
            self.active_aurora_syncs.remove(&app_id);
        }
    }

    /// Release official Steam handoff ownership once the handed-off session completes.
    pub(crate) fn end_official_handoff(&mut self, app_id: AppId) {
        self.official_handoffs.remove(&app_id);
        if self.notified_skips.get(&app_id) == Some(&SkipReason::OfficialSteamAuthority) {
            self.notified_skips.remove(&app_id);
        }
    }

    pub(crate) fn is_official_handoff(&self, app_id: AppId) -> bool {
        self.official_handoffs.contains(&app_id)
    }

    /// Report which client currently holds exclusive sync ownership for `app_id`, if any.
    pub(crate) fn current_owner(&self, app_id: AppId) -> Option<SyncAuthority> {
        if self.official_handoffs.contains(&app_id) {
            Some(SyncAuthority::OfficialSteamHandoff)
        } else if self.active_aurora_syncs.contains_key(&app_id) {
            Some(SyncAuthority::Aurora)
        } else {
            None
        }
    }

    /// Decide whether Aurora may run cloud download/upload/conflict checks for this target.
    pub(crate) fn evaluate(
        &self,
        owner: u64,
        app_id: AppId,
        config: Option<&model::CloudConfig>,
        authority: SyncAuthority,
    ) -> ScopeDecision {
        if self.owner == 0 || owner == 0 || app_id == 0 || self.owner != owner {
            return ScopeDecision::Skip(SkipReason::InvalidIdentity);
        }
        if authority == SyncAuthority::OfficialSteamHandoff || self.official_handoffs.contains(&app_id) {
            return ScopeDecision::Skip(SkipReason::OfficialSteamAuthority);
        }
        if !supports_cloud(config) {
            return ScopeDecision::Skip(SkipReason::UnsupportedByApp);
        }
        if !self.global_enabled {
            return ScopeDecision::Skip(SkipReason::GlobalDisabled);
        }
        if self.disabled_apps.contains(&app_id) {
            return ScopeDecision::Skip(SkipReason::AppDisabled);
        }
        ScopeDecision::AllowAurora
    }

    /// Gate a cloud sync attempt. When skipped, returns a quiet `CloudReport`
    /// with zero conflicts, zero errors, zero transfers, and no review receipt.
    pub(crate) fn guard_sync(
        &self,
        target: &Target,
        authority: SyncAuthority,
    ) -> Result<(), model::CloudReport> {
        if self
            .evaluate(target.steam_id, target.app_id, target.config.as_ref(), authority)
            .allows_sync()
        {
            Ok(())
        } else {
            Err(model::CloudReport {
                app_id: target.app_id,
                ..Default::default()
            })
        }
    }

    /// Acquire an exclusive Aurora sync lease for `target`.
    /// Returns a quiet `CloudReport` (zero conflicts, zero errors, zero uploads)
    /// when disabled, unsupported, owned by an official Steam handoff, or when
    /// another Aurora sync is already active for the same app.
    pub(crate) fn try_acquire_aurora_sync(
        &mut self,
        target: &Target,
        authority: SyncAuthority,
    ) -> Result<SyncLease, model::CloudReport> {
        self.guard_sync(target, authority)?;
        if self.active_aurora_syncs.contains_key(&target.app_id) {
            return Err(model::CloudReport {
                app_id: target.app_id,
                ..Default::default()
            });
        }
        let token = Arc::new(());
        let lease = SyncLease {
            owner: target.steam_id,
            app_id: target.app_id,
            token: Arc::downgrade(&token),
        };
        self.active_aurora_syncs.insert(target.app_id, token);
        self.notified_skips.remove(&target.app_id);
        Ok(lease)
    }

    /// Release an active Aurora sync lease only if it still matches the current
    /// live lease for `app_id`.
    pub(crate) fn release_aurora_sync(&mut self, app_id: AppId, lease: &SyncLease) -> bool {
        if lease.owner != self.owner || lease.app_id != app_id { return false; }
        let matches = self
            .active_aurora_syncs
            .get(&app_id)
            .is_some_and(|current| Weak::ptr_eq(&Arc::downgrade(current), &lease.token));
        if matches {
            self.active_aurora_syncs.remove(&app_id);
        }
        matches
    }

    /// Decide whether a user-facing skip notice should be emitted.
    /// Quiet skip reasons (global/per-game disabled, unsupported app, official
    /// Steam handoff, duplicate in-flight sync) NEVER emit notifications, and
    /// non-quiet reasons are deduplicated per app to prevent duplicate notices.
    pub(crate) fn should_emit_skip_notice(&mut self, app_id: AppId, reason: SkipReason) -> bool {
        if reason.is_quiet() {
            return false;
        }
        if self.notified_skips.get(&app_id) == Some(&reason) {
            return false;
        }
        self.notified_skips.insert(app_id, reason);
        true
    }
}

/// Per-account save ownership metadata (resolved path, hash, size, and timestamps).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SaveOwnershipRecord {
    pub(crate) path: PathBuf,
    pub(crate) sha: String,
    pub(crate) bytes: u64,
    pub(crate) local_time: u64,
    pub(crate) cloud_time: Option<u64>,
}

/// Strictly isolates save ownership records, timestamps, and hashes by full
/// 64-bit SteamID so account switches never confuse Account A's local saves
/// with Account B's cloud state.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub(crate) struct AccountSaveLedger {
    active_owner: u64,
    records: BTreeMap<(u64, AppId, String, String), SaveOwnershipRecord>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl AccountSaveLedger {
    pub(crate) fn new(active_owner: u64) -> Self {
        Self {
            active_owner,
            records: BTreeMap::new(),
        }
    }

    pub(crate) fn active_owner(&self) -> u64 {
        self.active_owner
    }

    pub(crate) fn switch_account(&mut self, next_owner: u64) {
        self.active_owner = next_owner;
    }

    pub(crate) fn record(
        &mut self,
        owner: u64,
        app_id: AppId,
        scope: &str,
        cloud_name: &str,
        entry: SaveOwnershipRecord,
    ) -> Result<(), &'static str> {
        if owner == 0
            || owner != self.active_owner
            || app_id == 0
            || cloud_name.is_empty()
            || !valid_sha(scope)
            || !valid_sha(&entry.sha)
        {
            return Err(PAUSED);
        }
        self.records
            .insert((owner, app_id, scope.to_owned(), cloud_name.to_owned()), entry);
        Ok(())
    }

    pub(crate) fn lookup(
        &self,
        owner: u64,
        app_id: AppId,
        scope: &str,
        cloud_name: &str,
    ) -> Option<&SaveOwnershipRecord> {
        if owner == 0 || owner != self.active_owner || app_id == 0 || !valid_sha(scope) {
            return None;
        }
        self.records
            .get(&(owner, app_id, scope.to_owned(), cloud_name.to_owned()))
    }

    /// True when the observed file on disk matches another account's recorded save
    /// at the same path and has not been confirmed for `active_owner`.
    pub(crate) fn is_foreign_local_save(
        &self,
        active_owner: u64,
        app_id: AppId,
        path: &Path,
        local_sha: &str,
        local_bytes: u64,
    ) -> bool {
        if active_owner == 0 || app_id == 0 || !valid_sha(local_sha) {
            return true;
        }
        let owned_by_active = self.records.iter().any(|((owner, app, _, _), rec)| {
            *owner == active_owner
                && *app == app_id
                && rec.path == path
                && rec.sha == local_sha
                && rec.bytes == local_bytes
        });
        if owned_by_active {
            return false;
        }
        self.records.iter().any(|((owner, app, _, _), rec)| {
            *owner != active_owner
                && *app == app_id
                && rec.path == path
                && rec.sha == local_sha
                && rec.bytes == local_bytes
        })
    }

    /// Refuse unattended uploads when the active account does not match or the
    /// observed local file matches another account's save in a shared folder.
    pub(crate) fn verify_upload_ownership(
        &self,
        owner: u64,
        app_id: AppId,
        scope: &str,
        cloud_name: &str,
        path: &Path,
        local_sha: &str,
        local_bytes: u64,
    ) -> Result<(), &'static str> {
        if owner == 0
            || owner != self.active_owner
            || app_id == 0
            || cloud_name.is_empty()
            || !valid_sha(scope)
            || !valid_sha(local_sha)
        {
            return Err(PAUSED);
        }
        if self.is_foreign_local_save(owner, app_id, path, local_sha, local_bytes) {
            return Err(PAUSED);
        }
        if let Some(existing) = self.lookup(owner, app_id, scope, cloud_name)
            && existing.path != path
        {
            return Err(PAUSED);
        }
        Ok(())
    }
}

#[cfg(test)]
mod cloud_ownership {
    use super::*;
    const A: u64 = (1 << 32) + 71;
    const B: u64 = (2 << 32) + 71;

    fn sample(sha: &str) -> Proof {
        Proof {
            version: 1, owner: A, app: 9, scope: "c".repeat(40),
            files: BTreeMap::from([(key("slot", Path::new("shared")), FileVersion {
                sha: sha.repeat(40), bytes: 7, base: Some("f".repeat(40)), authorized: false,
            })]),
        }
    }

    fn test_plan(proof: Proof, sha: &str, remote: &str) -> bool {
        let mut check = Check { pending: Some(proof), present: 0 };
        check.observe("slot", Path::new("shared"), Some(&sha.repeat(40)), 7, Some(&remote.repeat(40)), Plan::Upload).is_ok()
            && check.complete()
    }

    #[test]
    fn fresh_manual_and_automatic_claims_require_the_same_full_owner_and_title() {
        let claim = offline::Claim::Verified(sample("a"));
        assert_eq!(validate_claim_identity(A, 9, &claim), Ok(()));
        assert_eq!(validate_claim_identity(B, 9, &claim), Err(PAUSED));
        assert_eq!(validate_claim_identity(A, 10, &claim), Err(PAUSED));
        assert_eq!(validate_claim_identity(0, 9, &offline::Claim::Absent), Err(PAUSED));
        assert_eq!(validate_claim_identity(A, 0, &offline::Claim::Absent), Err(PAUSED));
    }

    #[test]
    fn m48u_pending_check_binds_the_current_owner_and_app_before_observation() {
        let target = Target {
            app_id: 9,
            steam_id: A,
            install_dir: PathBuf::from("synthetic/library"),
            steam_root: None,
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        let storage = Storage(Vec::new());
        let mut proof = sample("a");
        proof.scope = scope(&target, &storage).unwrap();
        let claim = offline::Claim::Verified(proof.clone());

        for current in [
            Target { steam_id: B, ..target.clone() },
            Target { app_id: 10, ..target.clone() },
        ] {
            assert_eq!(validate_claim_identity(current.steam_id, current.app_id, &claim), Err(PAUSED));
            assert!(matches!(Check::new(&current, &storage, Some(proof.clone())), Err(PAUSED)));
        }

        let current = Check::new(&target, &storage, Some(proof)).expect("matching pending claim");
        assert_eq!(validate_claim_identity(A, 9, &claim), Ok(()));
        assert!(!current.complete(), "claim identity alone cannot complete a scan");
    }

    #[test]
    fn m48u_fresh_pending_check_revalidates_all_slots_after_abandoning_partial_scan() {
        let target = Target {
            app_id: 9,
            steam_id: A,
            install_dir: PathBuf::from("synthetic/library"),
            steam_root: None,
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        let storage = Storage(Vec::new());
        let mut initial = sample("f");
        initial.scope = scope(&target, &storage).unwrap();
        let mut queued = sample("a");
        queued.scope.clone_from(&initial.scope);
        queued.authorize(&initial, None).unwrap();

        let path = Path::new("shared");
        let another_path = Path::new("synthetic/other");
        let saved = "a".repeat(40);
        let previous = "f".repeat(40);
        queued.files.insert(key("other", another_path), FileVersion {
            sha: previous.clone(), bytes: 7, base: Some(previous.clone()), authorized: false,
        });

        {
            let mut partial = Check::new(&target, &storage, Some(queued.clone())).unwrap();
            assert_eq!(partial.observe("slot", path, Some(&saved), 7, Some(&previous), Plan::Upload), Ok(()));
            assert!(!partial.complete());
            // Abandon the scan. There is no commit or transfer in this test.
        }
        let mut retry = Check::new(&target, &storage, Some(queued)).unwrap();
        assert!(!retry.complete(), "a new check starts with no observations");
        assert_eq!(retry.observe("other", another_path, Some(&previous), 7, Some(&previous), Plan::Same), Ok(()));
        assert!(!retry.complete(), "an unchanged second slot cannot replace the earlier observation");
        assert_eq!(retry.observe("slot", path, Some(&saved), 7, Some(&previous), Plan::Upload), Ok(()));
        assert!(retry.complete(), "both confirmed observations belong to this attempt");
    }

    #[test]
    fn account_and_shared_file_version_are_both_required() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        assert!(queued.belongs(A, 9));
        assert!(!queued.belongs(B, 9));
        assert!(!queued.belongs(A, 10));
        assert!(test_plan(queued.clone(), "a", "f"));
        assert!(!test_plan(queued.clone(), "b", "f"));
        assert!(!test_plan(queued.clone(), "a", "c"));
        let old = queued.clone();
        assert!(queued.authorize(&sample("b"), Some(&old)).is_err());
    }

    #[test]
    fn a_shared_file_cannot_be_claimed_by_opening_and_closing_another_game_session() {
        let mut unchanged = sample("b");
        unchanged.authorize(&sample("b"), None).unwrap();
        assert!(!test_plan(unchanged, "b", "f"));
        let mut a = sample("a");
        a.authorize(&sample("f"), None).unwrap();
        let mut next = sample("a");
        next.authorize(&sample("a"), Some(&a)).unwrap();
        assert!(test_plan(next, "a", "f"));
    }

    #[test]
    fn unchanged_local_bytes_cannot_carry_an_offline_claim_across_a_new_sync_base() {
        let mut prior = sample("a");
        prior.authorize(&sample("f"), None).unwrap();
        let mut observed = sample("a");
        for slot in observed.files.values_mut() { slot.base = Some("d".repeat(40)); }
        assert!(!prior.same_files(&observed));
        assert!(observed.clone().authorize(&observed, Some(&prior)).is_err());
    }

    #[test]
    fn empty_queue_proof_must_match_the_account_game_and_volume() {
        let mut queued = sample("a");
        let scope = queued.scope.clone();
        assert!(!queued.confirms_empty(A, 9, &scope));
        queued.files.clear();
        assert!(queued.confirms_empty(A, 9, &scope));
        assert!(!queued.confirms_empty(B, 9, &scope));
        assert!(!queued.confirms_empty(A, 10, &scope));
        assert!(!queued.confirms_empty(A, 9, &"d".repeat(40)));
    }

    #[test]
    fn partial_local_scan_cannot_retire_a_missing_pending_slot() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let second = queued.files.values().next().unwrap().clone();
        queued.files.insert(key("slot2", Path::new("card/save")), second);
        let mut scan = BTreeMap::from([("slot".into(), "shared".into())]);
        assert!(!queued.pending_slots_present(&scan));
        scan.insert("slot2".into(), "other/save".into());
        assert!(!queued.pending_slots_present(&scan));
        scan.insert("slot2".into(), "card/save".into());
        assert!(queued.pending_slots_present(&scan));
    }

    #[test]
    fn equal_cloud_and_replacement_card_cannot_retire_a_different_queued_save() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let replacement = "d".repeat(40);
        let matches = |scope: &str, sha: &str, bytes| {
            queued.unreviewed_slot_matches(scope, "slot", Path::new("shared"), Some(sha), bytes)
        };
        assert!(!matches(&replacement, &"b".repeat(40), 7));
        assert!(!matches(&replacement, &"a".repeat(40), 8));
        assert!(matches(&replacement, &"a".repeat(40), 7));
        assert!(!matches(&queued.scope, &"b".repeat(40), 7));
        assert!(!matches(&queued.scope, &"a".repeat(40), 8));
        assert!(matches(&queued.scope, &"a".repeat(40), 7));
        assert!(!matches("", &"a".repeat(40), 7));
    }

    #[test]
    fn existing_slot_cannot_use_the_parent_as_a_substitute_for_its_mount() {
        let root = Path::new("library");
        let file = Path::new("library/slot");
        let check = |old, id| check_slot_mount(old, id, [root].into_iter(), file, |_| Ok(7));
        assert_eq!(check(Some(9), 9), Ok(()));
        assert_eq!(check(Some(9), 7), Err(PAUSED));
        assert_eq!(check(Some(7), 9), Err(PAUSED));
        assert_eq!(check(None, 7), Ok(()));
        assert_eq!(check(None, 9), Err(PAUSED));
    }

    #[test]
    fn new_slot_must_stay_on_the_original_save_mount() {
        let roots = [Path::new("root"), Path::new("root/saves")];
        let file = Path::new("root/saves/slot/new.sav");
        let check = |id| new_slot_mount(roots.into_iter(), file, |path| {
            if path == file { id } else if path == roots[1] { Ok(7) } else { Ok(3) }
        });
        assert_eq!(check(Ok(7)), Ok(()));
        assert_eq!(check(Ok(3)), Err(PAUSED));
        assert_eq!(check(Err(PAUSED)), Err(PAUSED));
        assert_eq!(new_slot_mount(roots.into_iter(), Path::new("other/file"), |_| Ok(7)), Err(PAUSED));
    }

    #[test]
    fn same_drive_account_switch_cannot_settle_a_different_pending_version() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let path = Path::new("shared");
        let matches = |sha: &str| {
            queued.unreviewed_slot_matches(&queued.scope, "slot", path, Some(sha), 7)
        };
        assert!(!matches(&"f".repeat(40)));
        assert!(matches(&"a".repeat(40)));
        let before = sample("b");
        let mut unchanged = before.clone();
        unchanged.authorize(&before, None).unwrap();
        assert!(unchanged.unreviewed_slot_matches(&queued.scope, "slot", path, Some(&"c".repeat(40)), 7));
    }

    #[test]
    fn no_extra_missing_or_retargeted_save_is_permitted() {
        let mut p = sample("a");
        p.authorize(&sample("f"), None).unwrap();
        let mut check = Check { pending: Some(p), present: 0 };
        assert!(!check.complete());
        let sha = "a".repeat(40);
        assert!(check.observe("another", Path::new("shared"), Some(&sha), 7, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("other"), Some(&sha), 7, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("shared"), Some(&sha), 8, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("shared"), Some(&sha), 7, None, Plan::Skip).is_err());
    }

    #[test]
    fn a_new_slot_and_a_confirmed_base_do_not_need_user_intervention() {
        let mut empty = sample("a");
        empty.files.clear();
        let mut new = sample("a");
        new.files.values_mut().next().unwrap().base = None;
        new.authorize(&empty, None).unwrap();
        let mut check = Check { pending: Some(new), present: 0 };
        assert!(check.observe("slot", Path::new("shared"), Some(&"a".repeat(40)), 7, None, Plan::Upload).is_ok());
        assert!(check.complete());
        let mut old = sample("a");
        old.authorize(&sample("f"), None).unwrap();
        assert!(test_plan(old, "a", "f"));
        let mut unknown = sample("a");
        unknown.authorize(&sample("b"), None).unwrap();
        assert!(!test_plan(unknown, "a", "f"));
        let mut missing = sample("a");
        missing.authorize(&empty, None).unwrap();
        assert!(!test_plan(missing, "a", "f"));
    }

    #[test]
    fn sd_card_swap_preserves_other_cards_pending_upload_on_matching_filenames() {
        let root = tempfile::tempdir().unwrap();
        let steam_root = root.path().join("steam");
        let card_a = root.path().join("sd-card-a/steamapps/common/Game");
        let card_b = root.path().join("sd-card-b/steamapps/common/Game");
        std::fs::create_dir_all(&steam_root).unwrap();
        std::fs::create_dir_all(card_a.join("saves")).unwrap();
        std::fs::create_dir_all(card_b.join("saves")).unwrap();

        let save_a = card_a.join("saves/slot1.sav");
        let save_b = card_b.join("saves/slot1.sav");
        std::fs::write(&save_a, b"card-a-save").unwrap();
        std::fs::write(&save_b, b"card-b-save").unwrap();

        let cfg = model::CloudConfig {
            quota: 1024 * 1024,
            max_files: 16,
            save_files: vec![model::SaveRule {
                root: "GameInstall".into(),
                path: "saves".into(),
                pattern: "*.sav".into(),
                recursive: false,
                platforms: vec![],
            }],
            root_overrides: vec![],
        };
        let target_a = Target {
            app_id: 42,
            steam_id: A,
            install_dir: card_a.clone(),
            steam_root: Some(steam_root.clone()),
            config: Some(cfg.clone()),
            cell_id: 0,
            prefix_user: None,
        };
        let target_b = Target {
            app_id: 42,
            steam_id: A,
            install_dir: card_b.clone(),
            steam_root: Some(steam_root),
            config: Some(cfg),
            cell_id: 0,
            prefix_user: None,
        };

        let storage_a = Storage::capture(&target_a).unwrap();
        let storage_b = Storage::capture(&target_b).unwrap();
        let scope_a = scope(&target_a, &storage_a).unwrap();
        let scope_b = scope(&target_b, &storage_b).unwrap();
        assert_ne!(scope_a, scope_b);

        let cloud_name = "%GameInstall%saves/slot1.sav";
        let proof_a = Proof {
            version: 1,
            owner: A,
            app: 42,
            scope: scope_a,
            files: BTreeMap::from([(
                key(cloud_name, &save_a),
                FileVersion {
                    sha: "a".repeat(40),
                    bytes: 11,
                    base: Some("f".repeat(40)),
                    authorized: true,
                },
            )]),
        };

        // Card B has the exact same filename, but a different storage scope & resolved path:
        // 1) Automatic replay check must pause instead of clearing Card A's pending upload.
        assert!(matches!(Check::new(&target_b, &storage_b, Some(proof_a.clone())), Err(PAUSED)));
        // 2) Manual pending-slot presence check must NOT treat Card B's matching filename as Card A's slot.
        let local_b = target_b.scan_local().unwrap();
        assert!(local_b.contains_key(cloud_name));
        assert!(!proof_a.pending_slots_present(&local_b));
        // 3) Even if Card B were remounted at the same path with different bytes on the same filename,
        //    unreviewed_slot_matches refuses to retire Card A's pending upload.
        assert!(!proof_a.unreviewed_slot_matches(&scope_b, cloud_name, &save_a, Some(&"b".repeat(40)), 11));
    }

    #[test]
    fn disabled_global_per_game_and_unsupported_apps_produce_zero_conflicts_and_zero_uploads() {
        let supported = model::CloudConfig {
            quota: 1024 * 1024,
            max_files: 32,
            save_files: vec![],
            root_overrides: vec![],
        };
        let auto_cloud_only = model::CloudConfig {
            quota: 0,
            max_files: 0,
            save_files: vec![model::SaveRule {
                root: "GameInstall".into(),
                path: "saves".into(),
                pattern: "*.sav".into(),
                recursive: false,
                platforms: vec![],
            }],
            root_overrides: vec![],
        };
        let empty_cfg = model::CloudConfig {
            quota: 0,
            max_files: 0,
            save_files: vec![],
            root_overrides: vec![],
        };

        assert!(supports_cloud(Some(&supported)));
        assert!(supports_cloud(Some(&auto_cloud_only)));
        assert!(!supports_cloud(None));
        assert!(!supports_cloud(Some(&empty_cfg)));

        let mut guard = SyncScopeGuard::new(A, true, [42]);
        assert_eq!(guard.owner(), A);

        // Supported, globally enabled, not excluded -> allowed for Aurora.
        let allowed_target = Target {
            app_id: 9,
            steam_id: A,
            install_dir: PathBuf::from("game-9"),
            steam_root: None,
            config: Some(supported.clone()),
            cell_id: 0,
            prefix_user: None,
        };
        assert_eq!(
            guard.evaluate(A, 9, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::AllowAurora
        );
        assert!(guard.guard_sync(&allowed_target, SyncAuthority::Aurora).is_ok());

        // Per-game disabled -> quiet skip with zero conflicts, zero errors, zero uploads, no prompt.
        let disabled_app_target = Target {
            app_id: 42,
            ..allowed_target.clone()
        };
        assert_eq!(
            guard.evaluate(A, 42, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::AppDisabled)
        );
        let skipped = guard
            .guard_sync(&disabled_app_target, SyncAuthority::Aurora)
            .unwrap_err();
        assert_eq!(skipped.app_id, 42);
        assert!(skipped.conflicts.is_empty());
        assert!(skipped.errors.is_empty());
        assert!(skipped.review.is_none());
        assert!(!skipped.review_changed);
        assert_eq!((skipped.uploaded, skipped.downloaded), (0, 0));

        // Unsupported app (config None or zero quota/max_files/save_files) -> quiet skip.
        for cfg in [None, Some(empty_cfg)] {
            let unsupported_target = Target {
                app_id: 99,
                config: cfg.clone(),
                ..allowed_target.clone()
            };
            assert_eq!(
                guard.evaluate(A, 99, cfg.as_ref(), SyncAuthority::Aurora),
                ScopeDecision::Skip(SkipReason::UnsupportedByApp)
            );
            let quiet = guard
                .guard_sync(&unsupported_target, SyncAuthority::Aurora)
                .unwrap_err();
            assert_eq!(quiet.app_id, 99);
            assert!(quiet.conflicts.is_empty() && quiet.errors.is_empty() && quiet.review.is_none());
            assert_eq!((quiet.uploaded, quiet.downloaded), (0, 0));
        }

        // Global cloud sync disabled -> quiet skip even for supported, non-excluded games.
        guard.set_global_enabled(false);
        assert_eq!(
            guard.evaluate(A, 9, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::GlobalDisabled)
        );
        let global_quiet = guard
            .guard_sync(&allowed_target, SyncAuthority::Aurora)
            .unwrap_err();
        assert!(global_quiet.conflicts.is_empty() && global_quiet.errors.is_empty());
        assert_eq!((global_quiet.uploaded, global_quiet.downloaded), (0, 0));

        // Re-enabling global sync preserves per-game exclusions; toggling per-game works cleanly.
        guard.set_global_enabled(true);
        assert_eq!(
            guard.evaluate(A, 42, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::AppDisabled)
        );
        guard.set_app_disabled(42, false);
        assert_eq!(
            guard.evaluate(A, 42, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::AllowAurora
        );
        guard.set_app_disabled(42, true);
        assert_eq!(
            guard.evaluate(A, 42, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::AppDisabled)
        );
    }

    #[test]
    fn official_steam_handoff_enforces_single_authority_and_account_switch_isolates_state() {
        let supported = model::CloudConfig {
            quota: 4096,
            max_files: 16,
            save_files: vec![],
            root_overrides: vec![],
        };
        let mut guard = SyncScopeGuard::new(A, true, []);
        let target_a = Target {
            app_id: 440,
            steam_id: A,
            install_dir: PathBuf::from("games/tf2"),
            steam_root: None,
            config: Some(supported.clone()),
            cell_id: 0,
            prefix_user: None,
        };

        // Explicit handoff launch -> official Steam is sole authority; Aurora skips quietly.
        assert_eq!(
            guard.evaluate(A, 440, Some(&supported), SyncAuthority::OfficialSteamHandoff),
            ScopeDecision::Skip(SkipReason::OfficialSteamAuthority)
        );
        let handoff_report = guard
            .guard_sync(&target_a, SyncAuthority::OfficialSteamHandoff)
            .unwrap_err();
        assert!(handoff_report.conflicts.is_empty() && handoff_report.errors.is_empty());
        assert_eq!((handoff_report.uploaded, handoff_report.downloaded), (0, 0));

        // Active handoff lease blocks concurrent Aurora pre/post/background sync for app 440,
        // without blocking an unrelated Aurora-launched app (app 570).
        guard.begin_official_handoff(440);
        assert!(guard.is_official_handoff(440));
        assert!(!guard.is_official_handoff(570));
        assert_eq!(
            guard.evaluate(A, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::OfficialSteamAuthority)
        );
        assert_eq!(
            guard.evaluate(A, 570, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::AllowAurora
        );

        // Releasing the handoff restores Aurora authority for subsequent non-handoff launches.
        guard.end_official_handoff(440);
        assert!(!guard.is_official_handoff(440));
        assert_eq!(
            guard.evaluate(A, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::AllowAurora
        );

        // Wrong owner or zero identity is always refused.
        assert_eq!(
            guard.evaluate(B, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::InvalidIdentity)
        );
        assert_eq!(
            guard.evaluate(0, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::InvalidIdentity)
        );
        assert_eq!(
            guard.evaluate(A, 0, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::InvalidIdentity)
        );

        // Switching accounts clears previous handoff leases and applies Account B's scope.
        guard.begin_official_handoff(440);
        guard.switch_account(B, true, [570]);
        assert_eq!(guard.owner(), B);
        assert!(!guard.is_official_handoff(440));
        assert_eq!(
            guard.evaluate(A, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::InvalidIdentity)
        );
        assert_eq!(
            guard.evaluate(B, 440, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::AllowAurora
        );
        assert_eq!(
            guard.evaluate(B, 570, Some(&supported), SyncAuthority::Aurora),
            ScopeDecision::Skip(SkipReason::AppDisabled)
        );
    }

    #[test]
    fn account_switch_isolates_ownership_records_timestamps_and_hashes_in_shared_folder() {
        let scope_a = "1".repeat(40);
        let scope_b = "2".repeat(40);
        let sha_a = "a".repeat(40);
        let sha_b = "b".repeat(40);
        let shared_path = PathBuf::from("common/Game/saves/slot1.sav");
        let slot_name = "%GameInstall%saves/slot1.sav";

        // Account A and Account B share the same low 32-bit account ID (71) and same install folder.
        let mut ledger = AccountSaveLedger::new(A);
        assert_eq!(ledger.active_owner(), A);
        ledger
            .record(
                A,
                42,
                &scope_a,
                slot_name,
                SaveOwnershipRecord {
                    path: shared_path.clone(),
                    sha: sha_a.clone(),
                    bytes: 128,
                    local_time: 1_700_000_100,
                    cloud_time: Some(1_700_000_090),
                },
            )
            .unwrap();
        assert!(
            ledger
                .verify_upload_ownership(A, 42, &scope_a, slot_name, &shared_path, &sha_a, 128)
                .is_ok()
        );
        // Cannot record for Account B while Account A is active.
        assert_eq!(
            ledger.record(
                B,
                42,
                &scope_b,
                slot_name,
                SaveOwnershipRecord {
                    path: shared_path.clone(),
                    sha: sha_b.clone(),
                    bytes: 256,
                    local_time: 1_700_000_200,
                    cloud_time: None,
                },
            ),
            Err(PAUSED)
        );

        // Switch to Account B: Account A's timestamps/hashes are invisible to Account B.
        ledger.switch_account(B);
        assert_eq!(ledger.active_owner(), B);
        assert!(ledger.lookup(A, 42, &scope_a, slot_name).is_none());
        assert!(ledger.lookup(B, 42, &scope_a, slot_name).is_none());
        assert!(ledger.lookup(B, 42, &scope_b, slot_name).is_none());

        // Account A's local save still sitting in the shared directory is flagged as foreign
        // for Account B and cannot be silently uploaded as Account B's cloud state.
        assert!(ledger.is_foreign_local_save(B, 42, &shared_path, &sha_a, 128));
        assert_eq!(
            ledger.verify_upload_ownership(B, 42, &scope_b, slot_name, &shared_path, &sha_a, 128),
            Err(PAUSED)
        );

        // Account B's own distinct save is permitted and tracked independently from Account A.
        assert!(!ledger.is_foreign_local_save(B, 42, &shared_path, &sha_b, 256));
        assert!(
            ledger
                .verify_upload_ownership(B, 42, &scope_b, slot_name, &shared_path, &sha_b, 256)
                .is_ok()
        );
        ledger
            .record(
                B,
                42,
                &scope_b,
                slot_name,
                SaveOwnershipRecord {
                    path: shared_path.clone(),
                    sha: sha_b.clone(),
                    bytes: 256,
                    local_time: 1_700_000_500,
                    cloud_time: Some(1_700_000_500),
                },
            )
            .unwrap();
        let rec_b = ledger.lookup(B, 42, &scope_b, slot_name).unwrap();
        assert_eq!(rec_b.sha, sha_b);
        assert_eq!(rec_b.local_time, 1_700_000_500);
        assert_eq!(rec_b.cloud_time, Some(1_700_000_500));

        // Switching back to Account A restores A's isolated record untouched.
        ledger.switch_account(A);
        let rec_a = ledger.lookup(A, 42, &scope_a, slot_name).unwrap();
        assert_eq!(rec_a.sha, sha_a);
        assert_eq!(rec_a.local_time, 1_700_000_100);
        assert_eq!(rec_a.cloud_time, Some(1_700_000_090));
        // Account B's newly written save is now foreign to Account A.
        assert!(ledger.is_foreign_local_save(A, 42, &shared_path, &sha_b, 256));
        assert_eq!(
            ledger.verify_upload_ownership(A, 42, &scope_a, slot_name, &shared_path, &sha_b, 256),
            Err(PAUSED)
        );
    }

    #[test]
    fn single_sync_owner_lease_revokes_on_official_handoff_disable_and_account_switch() {
        let supported = model::CloudConfig {
            quota: 4096,
            max_files: 16,
            save_files: vec![],
            root_overrides: vec![],
        };
        let target = Target {
            app_id: 440,
            steam_id: A,
            install_dir: PathBuf::from("games/tf2"),
            steam_root: None,
            config: Some(supported),
            cell_id: 0,
            prefix_user: None,
        };
        let mut guard = SyncScopeGuard::new(A, true, []);
        assert_eq!(guard.current_owner(440), None);

        // Acquire exclusive Aurora sync lease.
        let lease1 = guard
            .try_acquire_aurora_sync(&target, SyncAuthority::Aurora)
            .expect("first Aurora acquire should succeed");
        assert!(lease1.is_valid());
        assert_eq!((lease1.owner(), lease1.app_id()), (A, 440));
        assert_eq!(guard.current_owner(440), Some(SyncAuthority::Aurora));

        // Second concurrent Aurora acquire for the same app is quietly blocked.
        let concurrent = guard
            .try_acquire_aurora_sync(&target, SyncAuthority::Aurora)
            .unwrap_err();
        assert_eq!(concurrent.app_id, 440);
        assert!(concurrent.conflicts.is_empty() && concurrent.errors.is_empty());
        assert_eq!((concurrent.uploaded, concurrent.downloaded), (0, 0));

        // Official Steam handoff immediately revokes the live Aurora lease.
        guard.begin_official_handoff(440);
        assert!(!lease1.is_valid());
        assert_eq!(guard.current_owner(440), Some(SyncAuthority::OfficialSteamHandoff));
        assert!(guard.try_acquire_aurora_sync(&target, SyncAuthority::Aurora).is_err());

        // Ending handoff restores Aurora authority; stale lease cannot release the new lease.
        guard.end_official_handoff(440);
        let lease2 = guard
            .try_acquire_aurora_sync(&target, SyncAuthority::Aurora)
            .expect("acquire after handoff end should succeed");
        assert!(!guard.release_aurora_sync(440, &lease1));
        assert!(lease2.is_valid());

        // Per-game disable immediately revokes live Aurora lease.
        guard.set_app_disabled(440, true);
        assert!(!lease2.is_valid());
        assert_eq!(guard.current_owner(440), None);
        guard.set_app_disabled(440, false);

        // Global disable immediately revokes live Aurora lease.
        let lease3 = guard
            .try_acquire_aurora_sync(&target, SyncAuthority::Aurora)
            .unwrap();
        guard.set_global_enabled(false);
        assert!(!lease3.is_valid());
        guard.set_global_enabled(true);

        // Account switch immediately revokes live Aurora lease.
        let lease4 = guard
            .try_acquire_aurora_sync(&target, SyncAuthority::Aurora)
            .unwrap();
        guard.switch_account(B, true, []);
        assert!(!lease4.is_valid());
        assert_eq!(guard.current_owner(440), None);

        // Quiet skip reasons emit zero notifications; non-quiet reasons deduplicate.
        for reason in [
            SkipReason::GlobalDisabled,
            SkipReason::AppDisabled,
            SkipReason::UnsupportedByApp,
            SkipReason::OfficialSteamAuthority,
            SkipReason::AuroraSyncInProgress,
        ] {
            assert!(reason.is_quiet());
            assert!(!guard.should_emit_skip_notice(440, reason));
            assert!(!guard.should_emit_skip_notice(440, reason));
        }
        assert!(guard.should_emit_skip_notice(440, SkipReason::InvalidIdentity));
        assert!(!guard.should_emit_skip_notice(440, SkipReason::InvalidIdentity));
    }

    #[tokio::test]
    async fn run_begin_rejects_unsupported_app_without_ufs_config() {
        let root = tempfile::tempdir().unwrap();
        let none_target = Target {
            app_id: 99,
            steam_id: A,
            install_dir: root.path().to_path_buf(),
            steam_root: None,
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        assert!(Run::begin(none_target.clone()).await.is_none());

        let empty_ufs_target = Target {
            config: Some(model::CloudConfig {
                quota: 0,
                max_files: 0,
                save_files: vec![],
                root_overrides: vec![],
            }),
            ..none_target
        };
        assert!(Run::begin(empty_ufs_target).await.is_none());
    }
}
