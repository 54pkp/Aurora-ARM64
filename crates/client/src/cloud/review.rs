//! A side choice belongs to one observed set of saves. Only an opaque,
//! process-local receipt leaves the engine. Never log or persist this table.
use super::{CloudConflict, CloudReport, Mode, RemoteFile, Target, Tombstone};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const CHANGED: &str = "The saves changed while you were deciding. Check Steam Cloud again.";

pub(super) const BACKUP_MANIFEST: &str = "manifest.json";
const BACKUP_FILES_DIR: &str = "files";

fn is_valid_sha1(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(PartialEq, Eq)]
struct Version {
    path: PathBuf,
    raw: String,
    local: String,
    remote: String,
    base: Option<String>,
    metadata: [u64; 4],
    tombstones: BTreeSet<Tombstone>,
}

type Files = BTreeMap<String, Version>;

// Other slots can turn into ordinary transfers while a dialog is open.
// The user's choice must not also accept a newly changed index or slot.
#[derive(PartialEq, Eq)]
struct Transfer {
    path: PathBuf,
    name: String,
    plan: super::Plan,
    local: Option<String>,
    remote: Option<String>,
    local_time: Option<u64>,
    remote_metadata: Option<(u64, u64)>,
    tombstones: BTreeSet<Tombstone>,
}

// Only for the live dialog. These filesystem identities must not be
// included in the durable queue or the public report.
#[derive(PartialEq, Eq)]
struct Binding {
    scope: String,
    // For each distinct parent, record missing depth and the nearest
    // existing directory's (device, inode). None means inspection failed.
    parents: Option<Vec<(usize, u64, u64)>>,
}

pub(crate) struct Review {
    receipt: Arc<()>,
    // Some(None) is an actual measurement whose capacity could not be verified.
    restore_observation: Option<Option<super::space::Observation>>,
    previous_restore_observation: Option<Option<super::space::Observation>>,
    account: u64,
    app: u32,
    dir: PathBuf,
    root: Option<PathBuf>,
    prefix: Option<PathBuf>,
    files: Files,
    transfers: Vec<Transfer>,
    previous: Option<(Files, Vec<Transfer>)>,
    storage: Option<Binding>,
    storage_changed: bool,
    answering: bool,
    pending: Option<crate::offline::Claim>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Inspect,
    Apply,
    Refresh,
}

impl Review {
    pub(crate) fn new(t: &Target, previous: Option<Self>, receipt: Option<&Arc<()>>) -> Self {
        let mut previous = previous.filter(|old| {
            receipt.is_some_and(|id| Arc::ptr_eq(id, &old.receipt))
                && old.account == t.steam_id
                && old.app == t.app_id
                && old.dir == t.install_dir
                && old.root == t.steam_root
                && old.prefix == t.prefix_user
        });
        Self {
            receipt: Arc::new(()),
            restore_observation: None,
            previous_restore_observation: previous.as_mut().and_then(|old| old.restore_observation.take()),
            account: t.steam_id,
            app: t.app_id,
            dir: t.install_dir.clone(),
            root: t.steam_root.clone(),
            prefix: t.prefix_user.clone(),
            files: Files::new(),
            pending: previous.as_mut().and_then(|old| old.pending.take()),
            storage: previous.as_mut().and_then(|old| old.storage.take()),
            storage_changed: false,
            transfers: Vec::new(),
            previous: previous.map(|old| (old.files, old.transfers)),
            answering: receipt.is_some(),
        }
    }

    // Identical paths, timestamps and bytes can belong to a replacement
    // drive. A new preview is required even when the choice is unchanged.
    pub(super) fn bind_storage(&mut self, scope: String) {
        let parents = self.parent_ids(directory_stamp);
        self.bind(Binding { scope, parents });
    }

    fn bind(&mut self, current: Binding) {
        // An answer against a different directory cannot issue a retry receipt
        // for that copy. This is a changed source, not a failed directory scan.
        self.storage_changed |= self.answering && current.parents.is_some()
            && self.storage.as_ref().is_some_and(|old| old != &current);
        if current.parents.is_none() || self.storage.as_ref() != Some(&current) {
            self.previous = None;
        }
        self.storage = Some(current);
    }

    // A save directory can be a separate mount under unchanged outer
    // roots. Also bind the other transfers that this answer would release.
    fn parent_ids(
        &self, mut inspect: impl FnMut(&Path) -> std::io::Result<(u64, u64)>,
    ) -> Option<Vec<(usize, u64, u64)>> {
        let mut dirs = BTreeMap::new();
        for f in self.files.values() {
            dirs.insert(f.path.parent()?, true);
        }
        for t in &self.transfers {
            *dirs.entry(t.path.parent()?).or_default() |= t.local.is_some();
        }
        dirs.into_iter().map(|(dir, required)| {
            for (depth, path) in dir.ancestors().enumerate() {
                match inspect(path) {
                    Ok((dev, ino)) => return Some((depth, dev, ino)),
                    Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                }
            }
            None
        }).collect()
    }

    // The scan's BTreeMap gives a stable order across Check and Sync.
    pub(super) fn track_transfer(
        &mut self, plan: super::Plan, name: &str, path: &Path, local: Option<&str>, remote: Option<&RemoteFile>,
        tombstones: &[Tombstone],
    ) {
        if matches!(plan, super::Plan::Download | super::Plan::Upload) {
            self.transfers.push(Transfer {
                path: path.to_owned(),
                name: remote.map_or(name, |r| r.raw.as_str()).to_owned(),
                plan,
                local: local.map(str::to_owned),
                remote: remote.map(|r| r.sha.clone()),
                local_time: local.map(|_| super::mtime(path)),
                remote_metadata: remote.map(|r| (r.time, r.size)),
                tombstones: tombstones.iter().cloned().collect(),
            });
        }
    }

    pub(super) fn bind_pending(&mut self, claim: &crate::offline::Claim) {
        if self.previous.is_some() && self.pending.as_ref() != Some(claim) {
            self.previous = None;
        }
        self.pending = Some(claim.clone());
    }

    // A missing remote file is a separate observation. Never invent a
    // remote digest. Bind deletion history separately so a newly deleted
    // slot cannot be restored by an answer given before the deletion.
    pub(super) fn observe_local(
        &mut self, row: &CloudConflict, path: &Path, local: &str, base: Option<&String>,
        tombstones: &[Tombstone],
    ) -> bool {
        if !is_valid_sha1(local) {
            return false;
        }
        self.files.insert(row.name.clone(), Version {
            path: path.to_owned(), raw: String::new(), local: local.to_owned(),
            remote: String::new(), base: base.cloned(),
            metadata: [row.local_time, row.local_size, 0, 0],
            tombstones: tombstones.iter().cloned().collect(),
        }).is_none()
    }

    pub(super) fn observe(
        &mut self,
        c: &CloudConflict,
        path: &Path,
        local: &str,
        remote: &RemoteFile,
        base: Option<&String>,
        tombstones: &[Tombstone],
    ) -> bool {
        // A missing cloud digest cannot authenticate a later choice, even
        // when both size and timestamp are identical.
        if !is_valid_sha1(local) || !is_valid_sha1(&remote.sha) {
            return false;
        }
        self.files
            .insert(
                c.name.clone(),
                Version {
                    path: path.to_owned(),
                    raw: remote.raw.clone(),
                    local: local.to_owned(),
                    remote: remote.sha.clone(),
                    base: base.cloned(),
                    metadata: [c.local_time, c.local_size, c.cloud_time, c.cloud_size],
                    tombstones: tombstones.iter().cloned().collect(),
                },
            )
            .is_none()
    }

    pub(super) fn decide(&self, mode: Mode, local: &[String], cloud: &[String]) -> Decision {
        if self.storage_changed || self.storage.as_ref().is_some_and(|s| s.parents.is_none()) {
            return Decision::Refresh;
        }
        if !self.answering && local.is_empty() && cloud.is_empty() {
            return Decision::Inspect;
        }
        // Check the whole set, including conflicts which have disappeared,
        // before allowing even an unrelated file in this batch to move.
        let names: BTreeSet<_> = local.iter().chain(cloud).collect();
        if mode == Mode::Sync
            && self.account != 0
            && self.app != 0
            && !self.files.is_empty()
            && self.previous.as_ref().is_some_and(|(files, transfers)| files == &self.files && transfers == &self.transfers)
            && names.len() == local.len() + cloud.len()
            && names.into_iter().eq(self.files.keys())
        {
            Decision::Apply
        } else {
            Decision::Refresh
        }
    }

    /// Only compare an observation carried through the exact old receipt and
    /// account/app/storage target; the engine's version decision still gates
    /// the entire batch independently.
    pub(super) fn record_restore_observation(&mut self, actual: Option<super::space::Observation>) -> bool {
        let changed = match (self.previous_restore_observation.as_ref(), actual.as_ref()) {
            (Some(Some(old)), Some(new)) => old.materially_differs(new),
            (Some(None), None) | (None, _) => false,
            _ => true,
        };
        self.restore_observation = Some(actual);
        changed
    }

    pub(super) fn receipt(&self) -> Arc<()> {
        self.receipt.clone()
    }

    /// Called by the session loop only after its generation and grant checks.
    pub(crate) fn publish(mut self, report: &mut CloudReport) -> Option<Self> {
        // Reusing a report buffer must never retain the previous dialog's handle.
        report.review = None;
        report.restore_receipt = None;
        if self.account == 0 || self.app == 0 || report.app_id != self.app {
            return None;
        }
        if self.storage_changed || self.storage.as_ref().is_some_and(|s| s.parents.is_none()) {
            report.conflicts.clear();
            report.review_changed = true;
            let reason = if self.storage_changed { CHANGED } else { super::SCAN_FAILED };
            report.errors.push((String::new(), reason.into()));
            return None;
        }
        if !report.errors.is_empty()
            || self.files.is_empty()
            || report.conflicts.len() != self.files.len()
        {
            return None;
        }
        // Equal counts are not enough: a duplicated row can hide a companion,
        // or carry old timestamps/sizes while the scanned record has changed.
        let mut seen = BTreeSet::new();
        if !report.conflicts.iter().all(|c| seen.insert(&c.name) && self.files.get(&c.name)
            .is_some_and(|v| v.metadata == [c.local_time, c.local_size, c.cloud_time, c.cloud_size]))
        {
            report.conflicts.clear();
            report.review_changed = true;
            return None;
        }
        self.previous = None;
        self.previous_restore_observation = None;
        report.review = Some(self.receipt.clone());
        if let Some(observation) = &self.restore_observation {
            report.bind_restore_space(observation.as_ref().map_or(model::RestoreSpace::Unknown,
                super::space::Observation::summary));
        }
        Some(self)
    }

    /// Build a dual-side conflict summary exposing BOTH local and cloud versions
    /// (file counts, paths, timestamps, byte sizes, and exact consequences),
    /// with `ConflictChoice::Cancel` as the mandatory default action.
    #[cfg(test)]
    pub(crate) fn summary(&self) -> ConflictSummary {
        let mut items = Vec::with_capacity(self.files.len());
        let mut local_bytes: u64 = 0;
        let mut local_newest: u64 = 0;
        let mut local_oldest: Option<u64> = None;
        let mut cloud_count: usize = 0;
        let mut cloud_bytes: u64 = 0;
        let mut cloud_newest: u64 = 0;
        let mut cloud_oldest: Option<u64> = None;

        for (cloud_name, v) in &self.files {
            let [local_time, local_size, cloud_time, cloud_size] = v.metadata;
            let cloud_exists = !v.remote.is_empty();
            local_bytes = local_bytes.saturating_add(local_size);
            local_newest = local_newest.max(local_time);
            local_oldest = Some(local_oldest.map_or(local_time, |old| old.min(local_time)));

            if cloud_exists {
                cloud_count += 1;
                cloud_bytes = cloud_bytes.saturating_add(cloud_size);
                cloud_newest = cloud_newest.max(cloud_time);
                cloud_oldest = Some(cloud_oldest.map_or(cloud_time, |old| old.min(cloud_time)));
            }

            let keep_local_consequence = if cloud_exists {
                format!(
                    "Uploads local save ({local_size} bytes, ts {local_time}) and overwrites Steam Cloud copy ({cloud_size} bytes, ts {cloud_time})."
                )
            } else {
                format!(
                    "Uploads local-only save ({local_size} bytes, ts {local_time}) to Steam Cloud."
                )
            };
            let keep_cloud_consequence = if cloud_exists {
                format!(
                    "Creates a timestamped local backup of local save ({local_size} bytes, ts {local_time}) first, then overwrites local file with Steam Cloud copy ({cloud_size} bytes, ts {cloud_time})."
                )
            } else {
                "No Steam Cloud copy exists for this file; local file will not be deleted."
                    .to_owned()
            };

            items.push(ConflictItem {
                cloud_name: cloud_name.clone(),
                local_path: v.path.clone(),
                local: SideVersion {
                    exists: true,
                    timestamp: local_time,
                    size_bytes: local_size,
                    sha1: Some(v.local.clone()),
                },
                cloud: SideVersion {
                    exists: cloud_exists,
                    timestamp: cloud_time,
                    size_bytes: cloud_size,
                    sha1: cloud_exists.then(|| v.remote.clone()),
                },
                keep_local_consequence,
                keep_cloud_consequence,
            });
        }

        let local_count = items.len();
        let has_local_only = local_count > cloud_count;
        let keep_local_consequence = format!(
            "Keeps {local_count} local save file(s) ({local_bytes} bytes total) and uploads them to Steam Cloud, replacing {cloud_count} conflicting cloud file(s)."
        );
        let keep_cloud_consequence = if has_local_only {
            format!(
                "Backs up existing local saves first before overwriting with {cloud_count} Steam Cloud file(s) ({cloud_bytes} bytes total); local-only files will not be deleted."
            )
        } else {
            format!(
                "Creates an atomic timestamped local backup first, then overwrites {local_count} local save file(s) with {cloud_count} Steam Cloud file(s) ({cloud_bytes} bytes total)."
            )
        };

        ConflictSummary {
            app_id: self.app,
            account: self.account,
            default_choice: ConflictChoice::Cancel,
            local_summary: SideAggregate {
                file_count: local_count,
                total_bytes: local_bytes,
                newest_timestamp: local_newest,
                oldest_timestamp: local_oldest.unwrap_or(0),
            },
            cloud_summary: SideAggregate {
                file_count: cloud_count,
                total_bytes: cloud_bytes,
                newest_timestamp: cloud_newest,
                oldest_timestamp: cloud_oldest.unwrap_or(0),
            },
            items,
            keep_local_consequence,
            keep_cloud_consequence,
            cancel_consequence:
                "Cancels conflict resolution and leaves all local and Steam Cloud save files untouched."
                    .to_owned(),
        }
    }

    /// Evaluate an explicit user choice against this verified review.
    /// `ConflictChoice::Cancel` ALWAYS aborts with zero local or cloud mutations.
    pub(crate) fn resolve_choice(&self, mode: Mode, choice: &ConflictChoice) -> ResolutionPlan {
        let (keep_local, keep_cloud) = match choice {
            ConflictChoice::Cancel => return ResolutionPlan::Cancelled,
            ConflictChoice::KeepLocal => (self.files.keys().cloned().collect(), Vec::new()),
            ConflictChoice::KeepCloud => {
                // Partition remote conflicts into `keep_cloud` and keep local-only
                // Auto-Cloud files in `keep_local` so they are never deleted or overwritten.
                // If every entry is local-only (zero remote copies), `KeepCloud` is invalid.
                let mut local_only = Vec::new();
                let mut remote = Vec::new();
                for (name, version) in &self.files {
                    if version.remote.is_empty() {
                        local_only.push(name.clone());
                    } else {
                        remote.push(name.clone());
                    }
                }
                if remote.is_empty() {
                    return ResolutionPlan::Refresh;
                }
                (local_only, remote)
            }
            ConflictChoice::PerFile {
                keep_local,
                keep_cloud,
            } => (keep_local.clone(), keep_cloud.clone()),
        };

        // Never overwrite or delete a local-only file when KeepCloud is requested.
        if keep_cloud
            .iter()
            .any(|name| self.files.get(name).is_some_and(|v| v.remote.is_empty()))
        {
            return ResolutionPlan::Refresh;
        }

        match self.decide(mode, &keep_local, &keep_cloud) {
            Decision::Inspect => ResolutionPlan::Inspect,
            Decision::Refresh => ResolutionPlan::Refresh,
            Decision::Apply => ResolutionPlan::Apply {
                keep_local,
                keep_cloud,
            },
        }
    }
}

/// Explicit resolution choice for a Steam Cloud conflict review.
/// Default is ALWAYS `Cancel` (never auto-overwrite or silently auto-resolve).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConflictChoice {
    /// Default safe action: keep both local and cloud saves completely untouched.
    #[default]
    Cancel,
    /// Keep local saves and upload them to replace cloud copies.
    KeepLocal,
    /// Keep cloud saves and overwrite local copies (only after atomic backup).
    KeepCloud,
    /// Explicit per-file selection covering every conflicting file exactly once.
    PerFile {
        keep_local: Vec<String>,
        keep_cloud: Vec<String>,
    },
}

/// Version metadata for one side (local or cloud) of a conflicting save file.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SideVersion {
    pub(crate) exists: bool,
    pub(crate) timestamp: u64,
    pub(crate) size_bytes: u64,
    pub(crate) sha1: Option<String>,
}

/// Aggregate file count, total byte size, and timestamp span for one conflict side.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SideAggregate {
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
    pub(crate) newest_timestamp: u64,
    pub(crate) oldest_timestamp: u64,
}

/// Dual-side details and explicit consequences for a single conflicting save file.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConflictItem {
    pub(crate) cloud_name: String,
    pub(crate) local_path: PathBuf,
    pub(crate) local: SideVersion,
    pub(crate) cloud: SideVersion,
    pub(crate) keep_local_consequence: String,
    pub(crate) keep_cloud_consequence: String,
}

/// Complete dual-side conflict presentation for UI review dialogs.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConflictSummary {
    pub(crate) app_id: u32,
    pub(crate) account: u64,
    pub(crate) default_choice: ConflictChoice,
    pub(crate) local_summary: SideAggregate,
    pub(crate) cloud_summary: SideAggregate,
    pub(crate) items: Vec<ConflictItem>,
    pub(crate) keep_local_consequence: String,
    pub(crate) keep_cloud_consequence: String,
    pub(crate) cancel_consequence: String,
}

/// Outcome of evaluating a user's `ConflictChoice` against a verified `Review`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolutionPlan {
    /// User chose Cancel (or left default): zero files modified.
    Cancelled,
    /// Initial inspection only; present the conflict dialog without modifying files.
    Inspect,
    /// Saves or storage changed (or selection invalid); require a fresh review.
    Refresh,
    /// Verified explicit choice ready for execution.
    Apply {
        keep_local: Vec<String>,
        keep_cloud: Vec<String>,
    },
}

/// One backed-up local save entry inside a timestamped pre-overwrite backup.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BackupEntry {
    pub cloud_name: String,
    pub original_path: PathBuf,
    pub backup_rel_path: PathBuf,
    pub sha1: String,
    pub size_bytes: u64,
}

/// Recoverable manifest for an atomic timestamped pre-overwrite local backup.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BackupReceipt {
    pub account: u64,
    pub app_id: u32,
    pub timestamp: u64,
    pub backup_dir: PathBuf,
    pub entries: Vec<BackupEntry>,
}

/// Result of restoring local save files from a pre-overwrite backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub restored_files: usize,
    pub backup_dir: PathBuf,
}

fn is_safe_rel_path(path: &Path) -> bool {
    let mut non_empty = false;
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(seg) if !seg.is_empty() => non_empty = true,
            _ => return false,
        }
    }
    non_empty
}

fn verify_no_symlink_components(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    if !is_safe_rel_path(rel) {
        return Err("invalid relative backup path".into());
    }
    let root_meta = std::fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if super::is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err("backup directory is missing or not a regular directory".into());
    }
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        cur.push(comp);
        let meta = std::fs::symlink_metadata(&cur).map_err(|e| e.to_string())?;
        if super::is_symlink_or_reparse(&meta) {
            return Err("refusing symlink inside backup directory".into());
        }
        let is_last = idx + 1 == comps.len();
        if !is_last && !meta.is_dir() {
            return Err("invalid directory component inside backup".into());
        }
        if is_last && !meta.is_file() {
            return Err("backup entry is not a regular file".into());
        }
    }
    Ok(cur)
}

impl BackupReceipt {
    /// Load and validate a persisted backup manifest from disk for recovery.
    pub fn load(backup_dir: &Path) -> Result<Self, String> {
        Self::load_scoped(backup_dir, None)?.ok_or_else(|| "Invalid backup receipt".to_owned())
    }

    /// Check account and app before reading or hashing any backed-up payload.
    pub(super) fn load_scoped(backup_dir: &Path, scope: Option<(u64, u32)>) -> Result<Option<Self>, String> {
        let Some((receipt, _)) = Self::read_manifest(backup_dir, scope)? else { return Ok(None) };
        receipt.verify()?;
        Ok(Some(receipt))
    }

    fn read_manifest(
        backup_dir: &Path, scope: Option<(u64, u32)>,
    ) -> Result<Option<(Self, SourceDirectories)>, String> {
        let dir_meta = std::fs::symlink_metadata(backup_dir).map_err(|e| e.to_string())?;
        if super::is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
            return Err("backup directory is not a valid directory".into());
        }
        let manifest_path = backup_dir.join(BACKUP_MANIFEST);
        let manifest_meta = std::fs::symlink_metadata(&manifest_path).map_err(|e| e.to_string())?;
        if super::is_symlink_or_reparse(&manifest_meta) || !manifest_meta.is_file() {
            return Err("backup manifest is missing or invalid".into());
        }
        let raw = std::fs::read(&manifest_path).map_err(|e| e.to_string())?;
        let receipt: Self = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if receipt.account == 0
            || receipt.app_id == 0
            || receipt.backup_dir != backup_dir
            || receipt.entries.is_empty()
        {
            return Err("backup manifest failed integrity checks".into());
        }
        if scope.is_some_and(|who| who != (receipt.account, receipt.app_id)) { return Ok(None) }
        let dirs: SourceDirectories = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        Ok(Some((receipt, dirs)))
    }

    // The network wait separates staging from replacement. Validate the persisted
    // manifest AND this rollback payload at the replacement boundary, not just
    // the receipt we once held in memory. Other saves' bytes needn't be reread.
    pub(super) fn verify_original(
        &self, owner: u64, app: u32, name: &str, path: &Path, expected: &str,
    ) -> Result<(), String> {
        let Some((disk, dirs)) = Self::read_manifest(&self.backup_dir, Some((owner, app)))?
            else { return Err(CHANGED.into()) };
        if &disk != self { return Err(CHANGED.into()); }
        let name = super::clean_name(name);
        let entry = self.entries.iter().find(|e| e.cloud_name == name
            && e.original_path == path && e.sha1 == expected).ok_or(CHANGED)?;
        // Legacy receipts without directory identity remain readable for recovery,
        // but do not authorize an automatic overwrite after a network wait.
        let stamps = dirs.source_dirs_v1.as_ref().ok_or(CHANGED)?;
        if stamps.get(&name) != Some(&source_directory_stamp(path)?) { return Err(CHANGED.into()); }
        self.verify_payload(entry)
    }

    /// A verified old backup is not permission to overwrite a newer local edit.
    pub(super) fn covers(&self, originals: &[(String, PathBuf, String)]) -> bool {
        let entries: BTreeMap<_, _> = self.entries.iter().map(|e| (e.cloud_name.as_str(), e)).collect();
        originals.iter().all(|(name, path, sha)| entries.get(super::clean_name(name).as_str())
            .is_some_and(|entry| entry.original_path == *path && entry.sha1 == *sha))
    }

    /// Verify every backed-up file exists, is not a symlink, and matches its SHA-1 and byte size.
    pub fn verify(&self) -> Result<(), String> {
        if self.account == 0 || self.app_id == 0 || self.entries.is_empty() {
            return Err("backup receipt is incomplete".into());
        }
        let mut names = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for entry in &self.entries {
            if !names.insert(&entry.cloud_name) || !paths.insert(&entry.original_path) {
                return Err("duplicate entry in backup receipt".into());
            }
            self.verify_payload(entry)?;
        }
        Ok(())
    }

    fn verify_payload(&self, entry: &BackupEntry) -> Result<(), String> {
        let parts = super::safe_rel_segments(&entry.cloud_name).ok_or(CHANGED)?;
        let mut expected_path = PathBuf::from(BACKUP_FILES_DIR);
        for part in parts { expected_path.push(part); }
        if !is_valid_sha1(&entry.sha1) || super::clean_name(&entry.cloud_name) != entry.cloud_name
            || expected_path != entry.backup_rel_path {
            return Err(CHANGED.into());
        }
        let file_path = verify_no_symlink_components(&self.backup_dir, &expected_path)?;
        let (sha, size) = super::hash_local(&file_path).map_err(|e| e.to_string())?;
        if sha != entry.sha1 || size != entry.size_bytes {
            return Err(format!("backup verification failed for {}: checksum or size mismatch", entry.cloud_name));
        }
        Ok(())
    }
}

// Additional manifest metadata, without changing the public BackupReceipt shape.
type DirectoryStamp = (u64, u64);
fn source_directory_stamp(path: &Path) -> Result<DirectoryStamp, String> {
    directory_stamp(path.parent().ok_or(CHANGED)?).map_err(|_| CHANGED.to_owned())
}

fn directory_stamp(dir: &Path) -> std::io::Result<DirectoryStamp> {
    let m = std::fs::symlink_metadata(dir)?;
    if !m.is_dir() || super::is_symlink_or_reparse(&m) {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    #[cfg(unix)]
    { use std::os::unix::fs::MetadataExt; Ok((m.dev(), m.ino())) }
    #[cfg(windows)]
    { use std::os::windows::fs::MetadataExt; Ok((m.creation_time(), 0)) }
    #[cfg(not(any(unix, windows)))]
    { Err(std::io::ErrorKind::Unsupported.into()) }
}

#[derive(Default, serde::Deserialize)]
struct SourceDirectories {
    #[serde(default)]
    source_dirs_v1: Option<BTreeMap<String, DirectoryStamp>>,
}

/// Create an atomic, verifiable, timestamped pre-overwrite backup of every existing
/// local save file in `targets`. If ANY validation, copy, checksum check, or manifest
/// write fails, removes any partial backup directory and returns `Err` fail-closed.
pub(crate) fn create_atomic_backup<'a>(
    backup_root: &Path,
    account: u64,
    app_id: u32,
    stamp: u64,
    targets: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> Result<Option<BackupReceipt>, String> {
    if account == 0 || app_id == 0 {
        return Err("missing account or app identity for backup".into());
    }
    match std::fs::symlink_metadata(backup_root) {
        Ok(meta) if super::is_symlink_or_reparse(&meta) || !meta.is_dir() => {
            return Err("backup root is not a writable directory".into());
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }

    let mut seen_names = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    let mut staged: Vec<(String, PathBuf, Vec<String>, String, u64)> = Vec::new();
    for (name, path) in targets {
        let clean = super::clean_name(name);
        if !seen_names.insert(clean.clone()) {
            return Err(format!("duplicate cloud save name in backup batch: {clean}"));
        }
        if !seen_paths.insert(path.to_path_buf()) {
            return Err("duplicate local save path in backup batch".into());
        }
        let segs = super::safe_rel_segments(&clean).ok_or_else(|| "invalid cloud backup path".to_string())?;
        match std::fs::symlink_metadata(path) {
            Ok(meta) if super::is_symlink_or_reparse(&meta) || !meta.is_file() => {
                return Err("refusing to back up symlink or non-regular file".into());
            }
            Ok(_) => {
                let (sha, size) = super::hash_local(path).map_err(|e| e.to_string())?;
                staged.push((clean, path.to_path_buf(), segs, sha, size));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }

    if staged.is_empty() {
        return Ok(None);
    }

    let source_dirs: BTreeMap<_, _> = staged.iter().map(|(name, path, _, _, _)| {
        Ok::<_, String>((name.clone(), source_directory_stamp(path)?))
    }).collect::<Result<_, _>>()?;
    let backup_dir = super::create_rollback_dir(backup_root, stamp)?;
    let populate = (|| -> Result<BackupReceipt, String> {
        let files_root = backup_dir.join(BACKUP_FILES_DIR);
        crate::store::ensure_private_dir(&files_root).map_err(|e| e.to_string())?;
        let mut entries = Vec::with_capacity(staged.len());
        for (cloud_name, original_path, segs, expected_sha, expected_size) in staged {
            super::backup_into(&files_root, &cloud_name, &original_path)?;
            let mut backup_rel_path = PathBuf::from(BACKUP_FILES_DIR);
            for seg in &segs {
                backup_rel_path.push(seg);
            }
            let backup_file = backup_dir.join(&backup_rel_path);
            let (actual_sha, actual_size) =
                super::hash_local(&backup_file).map_err(|e| e.to_string())?;
            if actual_sha != expected_sha || actual_size != expected_size {
                return Err("local save changed while creating pre-overwrite backup".into());
            }
            entries.push(BackupEntry {
                cloud_name,
                original_path,
                backup_rel_path,
                sha1: expected_sha,
                size_bytes: expected_size,
            });
        }
        let receipt = BackupReceipt {
            account,
            app_id,
            timestamp: stamp,
            backup_dir: backup_dir.clone(),
            entries,
        };
        for entry in &receipt.entries {
            if source_dirs.get(&entry.cloud_name) != Some(&source_directory_stamp(&entry.original_path)?) {
                return Err(CHANGED.into());
            }
        }
        let mut manifest = serde_json::to_value(&receipt).map_err(|e| e.to_string())?;
        manifest["source_dirs_v1"] = serde_json::to_value(&source_dirs).map_err(|e| e.to_string())?;
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        crate::store::write_private(&backup_dir.join(BACKUP_MANIFEST), &manifest_bytes)
            .map_err(|e| e.to_string())?;
        receipt.verify()?;
        Ok(receipt)
    })();

    match populate {
        Ok(receipt) => Ok(Some(receipt)),
        Err(err) => {
            let _ = std::fs::remove_dir_all(&backup_dir);
            Err(err)
        }
    }
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "missing target save parent directory".to_string())?;
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let parent_meta = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if super::is_symlink_or_reparse(&parent_meta) || !parent_meta.is_dir() {
        return Err("refusing symlink or non-directory save parent".into());
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (super::is_symlink_or_reparse(&meta) || meta.is_dir())
    {
        return Err("refusing to overwrite symlink or directory".into());
    }
    let mut tmp = super::cloud_temp(parent).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut tmp, bytes).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

// A restore may target different save roots for different games. Before
// writing anything, reject changed or ambiguous destinations, including a
// link or Windows reparse point above the immediate parent.
fn validate_restore_target(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.file_name().and_then(|n| n.to_str())
        .is_none_or(|n| !super::is_valid_cloud_segment(n))
        || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("invalid restore target path".into())
    }
    for part in path.ancestors() {
        match std::fs::symlink_metadata(part) {
            Ok(m) if super::is_symlink_or_reparse(&m) ||
                (part == path && !m.is_file()) || (part != path && !m.is_dir()) =>
                return Err("invalid restore target or linked parent".into()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Cleanly restore every local save file recorded in `receipt` from the verified
/// pre-overwrite backup without removing the backup itself.
pub fn restore_from_backup(receipt: &BackupReceipt) -> Result<RestoreOutcome, String> {
    restore_checked(receipt, |_| Ok(()))
}

pub(super) fn restore_checked(
    receipt: &BackupReceipt, allowed: impl Fn(&BackupEntry) -> Result<(), String>,
) -> Result<RestoreOutcome, String> {
    // A stale selection or removed/changed manifest is not permission to
    // restore an earlier set of paths, even when the payloads are intact.
    let Some((disk, dirs)) = BackupReceipt::read_manifest(&receipt.backup_dir, Some((receipt.account, receipt.app_id)))?
        else { return Err(CHANGED.into()) };
    if &disk != receipt { return Err("backup changed; review it again".into()) }
    disk.verify()?;
    let checked = |entry: &BackupEntry| -> Result<(), String> {
        allowed(entry)?;
        validate_restore_target(&entry.original_path)?;
        // Newly written manifests also bind the physical save parent. On Unix an SD
        // remount under an identical path must not receive another card's rollback.
        if let Some(stamps) = &dirs.source_dirs_v1
            && stamps.get(&entry.cloud_name) != Some(&source_directory_stamp(&entry.original_path)?) {
            return Err(CHANGED.into());
        }
        Ok(())
    };
    let mut targets = BTreeSet::new();
    for entry in &receipt.entries {
        checked(entry)?;
        if !targets.insert(&entry.original_path) { return Err("duplicate restore target".into()) }
    }
    for entry in &receipt.entries {
        let src = receipt.backup_dir.join(&entry.backup_rel_path);
        let bytes = std::fs::read(&src).map_err(|e| e.to_string())?;
        if bytes.len() as u64 != entry.size_bytes || super::hex(&super::sha1(&bytes)) != entry.sha1
        {
            return Err(format!(
                "backup file {} changed during restore",
                entry.cloud_name
            ));
        }
        checked(entry)?;
        atomic_write_file(&entry.original_path, &bytes)?;
    }
    Ok(RestoreOutcome {
        restored_files: receipt.entries.len(),
        backup_dir: receipt.backup_dir.clone(),
    })
}

/// Transfer direction tracked by an idempotent conflict-resolution retry journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum RetryDirection {
    /// Cloud wins: back up existing local saves first, then overwrite with cloud bytes.
    CloudWins,
    /// Local wins: upload local save bytes to replace cloud copies.
    LocalWins,
}

/// One planned transfer inside a conflict-resolution batch.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) struct PlannedTransfer {
    pub(crate) cloud_name: String,
    pub(crate) local_path: PathBuf,
    pub(crate) target_sha: String,
}

/// Summary of one execution attempt on a `RetryJournal`.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RetryOutcome {
    pub(crate) applied_this_attempt: usize,
    pub(crate) skipped_already_committed: usize,
    pub(crate) total_committed: usize,
    pub(crate) backup: Option<BackupReceipt>,
}

fn batch_fingerprint(
    account: u64,
    app_id: u32,
    direction: RetryDirection,
    items: &[PlannedTransfer],
) -> Result<String, String> {
    if account == 0 || app_id == 0 || items.is_empty() {
        return Err("invalid retry batch".into());
    }
    let mut seen_names = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    let mut canonical: Vec<(&str, &[u8], &str)> = Vec::with_capacity(items.len());
    for item in items {
        if item.cloud_name.is_empty() || !is_valid_sha1(&item.target_sha) {
            return Err("invalid transfer entry in retry batch".into());
        }
        if !seen_names.insert(item.cloud_name.as_str()) {
            return Err("duplicate cloud file in retry batch".into());
        }
        if !seen_paths.insert(item.local_path.as_path()) {
            return Err("duplicate local path in retry batch".into());
        }
        canonical.push((
            item.cloud_name.as_str(),
            item.local_path.as_os_str().as_encoded_bytes(),
            item.target_sha.as_str(),
        ));
    }
    canonical.sort_unstable();
    let mut buf = Vec::new();
    buf.extend_from_slice(&account.to_le_bytes());
    buf.extend_from_slice(&app_id.to_le_bytes());
    buf.push(match direction {
        RetryDirection::CloudWins => 1,
        RetryDirection::LocalWins => 2,
    });
    for (name, path, sha) in canonical {
        buf.extend_from_slice(&(name.len() as u64).to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(&(path.len() as u64).to_le_bytes());
        buf.extend_from_slice(path);
        buf.extend_from_slice(&(sha.len() as u64).to_le_bytes());
        buf.extend_from_slice(sha.as_bytes());
    }
    Ok(super::hex(&super::sha1(&buf)))
}

/// Idempotent retry and rollback coordinator for conflict resolution transfers.
/// Preserves the original pre-overwrite backup across interrupted retries, skips
/// already-committed files (never duplicating commits or overwriting the original
/// backup), and rejects stale retries if the batch items change.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RetryJournal {
    account: u64,
    app_id: u32,
    direction: RetryDirection,
    fingerprint: String,
    #[serde(default)]
    planned: Vec<PlannedTransfer>,
    backup: Option<BackupReceipt>,
    committed: BTreeMap<String, String>,
}

impl RetryJournal {
    pub(crate) fn new(
        account: u64,
        app_id: u32,
        direction: RetryDirection,
        items: &[PlannedTransfer],
    ) -> Result<Self, String> {
        let fingerprint = batch_fingerprint(account, app_id, direction, items)?;
        Ok(Self {
            account,
            app_id,
            direction,
            fingerprint,
            planned: items.to_vec(),
            backup: None,
            committed: BTreeMap::new(),
        })
    }

    /// A fresh both-sides scan may shrink an interrupted batch. Reuse its original
    /// rollback receipt only when every omitted target has demonstrably converged.
    fn resumes(&self, fresh: &Self, converged: &[PlannedTransfer]) -> bool {
        if (self.account, self.app_id, self.direction) != (fresh.account, fresh.app_id, fresh.direction) {
            return false;
        }
        if self.fingerprint == fresh.fingerprint { return true; }
        if self.planned.is_empty() || self.direction != RetryDirection::CloudWins { return false; }
        let prior: BTreeSet<_> = self.planned.iter().collect();
        let pending: BTreeSet<_> = fresh.planned.iter().collect();
        let same: BTreeSet<_> = converged.iter().collect();
        pending.is_subset(&prior) && prior.difference(&pending).all(|item| same.contains(*item))
    }

    fn all_converged(&self, converged: &[PlannedTransfer]) -> bool {
        if self.planned.is_empty() {
            return false;
        }
        let same: BTreeSet<_> = converged.iter().collect();
        self.planned.iter().all(|item| same.contains(item))
    }

    pub(crate) fn load_or_new(
        path: &Path, account: u64, app_id: u32, direction: RetryDirection,
        items: &[PlannedTransfer], converged: &[PlannedTransfer],
    ) -> Result<Self, String> {
        let fresh = Self::new(account, app_id, direction, items)?;
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(fresh),
            Err(e) => return Err(e.to_string()),
            Ok(meta) if super::is_symlink_or_reparse(&meta) || !meta.is_file() => {
                return Err("retry journal path is not a regular file".into());
            }
            Ok(_) => {}
        }
        let existing = match Self::load_scoped(path, Some((account, app_id))) {
            Ok(existing) => existing,
            // Upload journals hold no local rollback backup receipt (truth is always
            // reconciled against the fresh remote changelist). Do not let a truncated
            // or corrupt upload journal permanently wedge post-reconnect uploads.
            Err(_) if direction == RetryDirection::LocalWins => {
                let _ = std::fs::remove_file(path);
                return Ok(fresh);
            }
            // Never silently discard an unreadable CloudWins journal or its rollback receipt.
            Err(e) => return Err(e),
        };
        if existing.resumes(&fresh, converged) { return Ok(existing); }
        // If every transfer in the previous batch was already committed or converged
        // (e.g. a disconnect/crash happened right before removing the completed journal),
        // cleanly supersede it instead of wedging future cloud syncs forever.
        if !existing.planned.is_empty()
            && (existing.is_complete(&existing.planned) || existing.all_converged(converged))
        {
            return Ok(fresh);
        }
        // A disappeared companion is not proof that the interrupted batch
        // converged. Never replace its journal with a new rollback point for
        // overlapping targets unless we can prove zero files from the interrupted
        // batch were ever written on disk (e.g. crash before the first persist).
        if existing.backup.is_some()
            && !existing.all_originals_untouched()
            && fresh.planned.iter().any(|next| {
                existing.planned.iter().any(|old| {
                    old.local_path == next.local_path || old.cloud_name == next.cloud_name
                })
            })
        {
            return Err(CHANGED.into());
        }
        Ok(fresh)
    }

    /// Remove a stale retry journal after a clean settled sync if and only if
    /// it holds no unresolved partial download overwrites.
    pub(crate) fn cleanup_if_settled(
        path: &Path,
        account: u64,
        app_id: u32,
        direction: RetryDirection,
        converged: &[PlannedTransfer],
    ) {
        let Ok(meta) = std::fs::symlink_metadata(path) else { return };
        if super::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return;
        }
        match Self::load_scoped(path, Some((account, app_id))) {
            Ok(existing) if existing.direction == direction => {
                let settled = match direction {
                    RetryDirection::LocalWins => true,
                    RetryDirection::CloudWins => {
                        existing.backup.is_none()
                            || (!existing.planned.is_empty()
                                && (existing.is_complete(&existing.planned)
                                    || existing.all_converged(converged)))
                            || existing.all_originals_untouched()
                    }
                };
                if settled {
                    let _ = std::fs::remove_file(path);
                }
            }
            Err(_) if direction == RetryDirection::LocalWins => {
                let _ = std::fs::remove_file(path);
            }
            _ => {}
        }
    }

    /// True only when `committed` is empty AND every backed-up original file on disk
    /// still matches its pre-overwrite digest while every non-overwrite target stays
    /// absent — proving the interrupted batch never mutated any local save.
    fn all_originals_untouched(&self) -> bool {
        if !self.committed.is_empty() {
            return false;
        }
        let Some(receipt) = &self.backup else {
            return false;
        };
        let backed_up: BTreeSet<&Path> =
            receipt.entries.iter().map(|e| e.original_path.as_path()).collect();
        let originals_intact = receipt.entries.iter().all(|entry| {
            std::fs::symlink_metadata(&entry.original_path)
                .is_ok_and(|m| !super::is_symlink_or_reparse(&m) && m.is_file())
                && super::hash_local(&entry.original_path)
                    .is_ok_and(|(sha, size)| sha == entry.sha1 && size == entry.size_bytes)
        });
        if !originals_intact {
            return false;
        }
        self.planned.iter().all(|item| {
            backed_up.contains(item.local_path.as_path())
                || matches!(
                    std::fs::symlink_metadata(&item.local_path),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
        })
    }

    pub(crate) fn backup_receipt(&self) -> Option<&BackupReceipt> {
        self.backup.as_ref()
    }

    /// An interrupted plan owns its first receipt. Do not replace it with a
    /// backup of the intermediate state if files changed during an outage.
    pub(super) fn reuse_backup(&self, originals: &[(String, PathBuf, String)]) -> Result<bool, String> {
        match self.backup_receipt() {
            None => Ok(false),
            Some(first) => {
                if !first.covers(originals) { return Err(CHANGED.into()); }
                // Before resuming *any* file, rebind every pending overwrite to its
                // recorded save directory. Otherwise a later remounted slot can
                // fail after an earlier file has already been replaced.
                let Some((disk, dirs)) = BackupReceipt::read_manifest(
                    &first.backup_dir, Some((self.account, self.app_id)),
                )? else { return Err(CHANGED.into()) };
                if &disk != first { return Err(CHANGED.into()); }
                let stamps = dirs.source_dirs_v1.ok_or(CHANGED)?;
                for (name, path, _) in originals {
                    if stamps.get(&super::clean_name(name)) != Some(&source_directory_stamp(path)?) {
                        return Err(CHANGED.into());
                    }
                }
                Ok(true)
            },
        }
    }

    pub(crate) fn attach_backup(&mut self, receipt: BackupReceipt) -> Result<(), String> {
        if (receipt.account, receipt.app_id) != (self.account, self.app_id)
            || self.direction != RetryDirection::CloudWins { return Err(CHANGED.into()); }
        if let Some(first) = &self.backup {
            return if first == &receipt { Ok(()) } else { Err(CHANGED.into()) };
        }
        self.backup = Some(receipt);
        Ok(())
    }

    pub(crate) fn mark_committed(&mut self, cloud_name: String, target_sha: String) {
        self.committed.insert(cloud_name, target_sha);
    }

    pub(crate) fn is_committed(&self, cloud_name: &str, target_sha: &str) -> bool {
        self.committed
            .get(cloud_name)
            .is_some_and(|sha| sha == target_sha)
    }

    pub(crate) fn is_complete(&self, items: &[PlannedTransfer]) -> bool {
        !items.is_empty()
            && items
                .iter()
                .all(|item| self.is_committed(&item.cloud_name, &item.target_sha))
    }

    /// Persist this retry journal to private storage so an interrupted conflict
    /// resolution can resume idempotently without losing the pre-overwrite backup.
    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::store::write_private(path, &bytes).map_err(|e| e.to_string())
    }

    /// Reload and verify a persisted retry journal (and its pre-overwrite backup,
    /// if one was created) before resuming a conflict resolution attempt.
    #[cfg(test)]
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        Self::load_scoped(path, None)
    }

    fn load_scoped(path: &Path, scope: Option<(u64, u32)>) -> Result<Self, String> {
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if super::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err("retry journal path is not a regular file".into());
        }
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        let journal: Self = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if journal.account == 0 || journal.app_id == 0 || !is_valid_sha1(&journal.fingerprint) {
            return Err("retry journal failed integrity checks".into());
        }
        if scope.is_some_and(|who| who != (journal.account, journal.app_id)) {
            return Err("retry journal owner changed".into());
        }
        if !journal.planned.is_empty() && batch_fingerprint(
            journal.account, journal.app_id, journal.direction, &journal.planned,
        )? != journal.fingerprint {
            return Err(CHANGED.into());
        }
        if let Some(receipt) = &journal.backup {
            if (receipt.account, receipt.app_id) != (journal.account, journal.app_id)
                || scope.is_some() && receipt.backup_dir.parent() != path.parent()
            {
                return Err("retry backup belongs to another target".into());
            }
            let disk = BackupReceipt::load_scoped(&receipt.backup_dir, Some((journal.account, journal.app_id)))?;
            if disk.as_ref() != Some(receipt) { return Err(CHANGED.into()); }
        }
        Ok(journal)
    }

    /// Execute (or idempotently retry) a Cloud-wins conflict resolution.
    /// Creates and verifies a recoverable local backup BEFORE fetching or
    /// modifying any target file; aborts fail-closed if backup fails.
    #[cfg(test)]
    pub(crate) fn execute_cloud_wins(
        &mut self,
        backup_root: &Path,
        stamp: u64,
        items: &[PlannedTransfer],
        mut fetch: impl FnMut(&PlannedTransfer) -> Result<Vec<u8>, String>,
    ) -> Result<RetryOutcome, String> {
        if self.direction != RetryDirection::CloudWins {
            return Err("retry journal direction mismatch".into());
        }
        let fp = batch_fingerprint(self.account, self.app_id, self.direction, items)?;
        if fp != self.fingerprint {
            return Err(CHANGED.into());
        }

        // Create the pre-overwrite backup ONCE before the very first local mutation.
        // On retries, preserve and re-verify the original backup so we never back up
        // already-overwritten cloud bytes over the original local saves.
        if self.backup.is_none() && self.committed.is_empty() {
            self.backup = create_atomic_backup(
                backup_root,
                self.account,
                self.app_id,
                stamp,
                items
                    .iter()
                    .map(|item| (item.cloud_name.as_str(), item.local_path.as_path())),
            )?;
        } else if let Some(receipt) = &self.backup {
            receipt.verify()?;
        }

        let mut applied_this_attempt = 0usize;
        let mut skipped_already_committed = 0usize;
        for item in items {
            if self.is_committed(&item.cloud_name, &item.target_sha) {
                skipped_already_committed += 1;
                continue;
            }
            // If a prior attempt crashed after writing the verified target file
            // but before recording it in the journal, treat it as already committed
            // rather than re-fetching or overwriting the original backup.
            if self.backup.is_some()
                && let Ok(meta) = std::fs::symlink_metadata(&item.local_path)
                && !super::is_symlink_or_reparse(&meta)
                && meta.is_file()
                && let Ok((existing_sha, _)) = super::hash_local(&item.local_path)
                && existing_sha == item.target_sha
            {
                self.committed
                    .insert(item.cloud_name.clone(), item.target_sha.clone());
                skipped_already_committed += 1;
                continue;
            }
            let bytes = fetch(item)?;
            if super::hex(&super::sha1(&bytes)) != item.target_sha {
                return Err(format!(
                    "downloaded save for {} failed checksum verification",
                    item.cloud_name
                ));
            }
            atomic_write_file(&item.local_path, &bytes)?;
            self.committed
                .insert(item.cloud_name.clone(), item.target_sha.clone());
            applied_this_attempt += 1;
        }

        Ok(RetryOutcome {
            applied_this_attempt,
            skipped_already_committed,
            total_committed: self.committed.len(),
            backup: self.backup.clone(),
        })
    }

    /// Execute (or idempotently retry) a Local-wins conflict resolution without
    /// duplicating uploads or commits for already-committed files.
    #[cfg(test)]
    pub(crate) fn execute_local_wins(
        &mut self,
        items: &[PlannedTransfer],
        mut upload: impl FnMut(&PlannedTransfer, &[u8]) -> Result<(), String>,
    ) -> Result<RetryOutcome, String> {
        if self.direction != RetryDirection::LocalWins {
            return Err("retry journal direction mismatch".into());
        }
        let fp = batch_fingerprint(self.account, self.app_id, self.direction, items)?;
        if fp != self.fingerprint {
            return Err(CHANGED.into());
        }

        let mut applied_this_attempt = 0usize;
        let mut skipped_already_committed = 0usize;
        for item in items {
            if self.is_committed(&item.cloud_name, &item.target_sha) {
                skipped_already_committed += 1;
                continue;
            }
            let meta = std::fs::symlink_metadata(&item.local_path).map_err(|e| e.to_string())?;
            if super::is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err("refusing to upload symlink or non-regular file".into());
            }
            let bytes = std::fs::read(&item.local_path).map_err(|e| e.to_string())?;
            if super::hex(&super::sha1(&bytes)) != item.target_sha {
                return Err(CHANGED.into());
            }
            upload(item, &bytes)?;
            self.committed
                .insert(item.cloud_name.clone(), item.target_sha.clone());
            applied_this_attempt += 1;
        }

        Ok(RetryOutcome {
            applied_this_attempt,
            skipped_already_committed,
            total_committed: self.committed.len(),
            backup: None,
        })
    }

    /// Roll back all local overwrites by restoring from the verified pre-overwrite backup.
    #[cfg(test)]
    pub(crate) fn rollback(&mut self) -> Result<RestoreOutcome, String> {
        let Some(receipt) = self.backup.clone() else {
            return Err("no pre-overwrite backup available to restore".into());
        };
        let outcome = restore_from_backup(&receipt)?;
        self.committed.clear();
        Ok(outcome)
    }
}

#[cfg(test)]
mod cloud_policy {
    use super::*;

    fn target() -> Target {
        Target {
            app_id: 7,
            steam_id: 17,
            install_dir: "library".into(),
            steam_root: Some("root".into()),
            config: None,
            cell_id: 0,
            prefix_user: Some("prefix".into()),
        }
    }

    fn add(review: &mut Review, name: &str, path: &str, local: &str, remote: &str, raw: &str) -> CloudConflict {
        let row = CloudConflict {
            name: name.into(),
            local_time: 1,
            cloud_time: 2,
            local_size: 8,
            cloud_size: 8,
        };
        let file = RemoteFile {
            raw: raw.into(),
            sha: remote.repeat(40),
            time: 2,
            size: 8,
            size_reported: true,
        };
        assert!(review.observe(&row, Path::new(path), &local.repeat(40), &file, None, &[]));
        row
    }

    fn first() -> (Review, CloudReport) {
        let mut a = Review::new(&target(), None, None);
        let row = add(&mut a, "slot", "save", "a", "b", "slot");
        let mut report = CloudReport {
            app_id: 7,
            conflicts: vec![row],
            ..Default::default()
        };
        (a.publish(&mut report).unwrap(), report)
    }

    #[test]
    fn local_only_answer_cannot_restore_a_slot_deleted_during_review() {
        use proto::ECloudStoragePersistState::{
            KECloudStoragePersistStateDeleted as Deleted,
            KECloudStoragePersistStateForgotten as Forgotten,
        };
        let slot = CloudConflict {
            name: "saves/slot".into(), local_time: 10, local_size: 8, ..Default::default()
        };
        let observe = |review: &mut Review, history: &[Tombstone]| {
            review.bind_pending(&crate::offline::Claim::Legacy);
            assert!(review.observe_local(&slot, Path::new("shared/slot"), &"a".repeat(40), None, history));
            add(review, "index", "shared/index", "b", "c", "index")
        };
        let deleted = Tombstone {
            raw: slot.name.clone(), state: Deleted, time: Some(11), size: Some(8), sha: Some(vec![1; 20]),
        };
        let legacy = Tombstone { raw: "saves//slot".into(), ..deleted.clone() };
        let local = [slot.name.clone()];
        let cloud = ["index".to_owned()];
        let check = |before: &[Tombstone], after: &[Tombstone], expected: Decision| {
            let mut preview = Review::new(&target(), None, None);
            let index = observe(&mut preview, before);
            let mut report = CloudReport {
                app_id: 7, conflicts: vec![slot.clone(), index], ..Default::default()
            };
            let old = preview.publish(&mut report).unwrap();
            let mut answer = Review::new(&target(), Some(old), report.review.as_ref());
            observe(&mut answer, after);
            // A stale local choice must also block the companion index download.
            assert_eq!(answer.decide(Mode::Sync, &local, &cloud), expected);
            if expected == Decision::Refresh {
                let refreshed = answer.publish(&mut report).unwrap();
                let mut retry = Review::new(&target(), Some(refreshed), report.review.as_ref());
                observe(&mut retry, after);
                assert_eq!(retry.decide(Mode::Sync, &local, &cloud), Decision::Apply);
            }
        };
        let one = std::slice::from_ref(&deleted);
        check(&[], one, Decision::Refresh);
        check(one, &[], Decision::Refresh);
        for changed in [
            Tombstone { state: Forgotten, ..deleted.clone() },
            Tombstone { time: Some(12), ..deleted.clone() },
            Tombstone { sha: Some(vec![2; 20]), ..deleted.clone() },
            Tombstone { size: None, ..deleted.clone() },
            legacy.clone(),
        ] {
            check(one, &[changed], Decision::Refresh);
        }
        let aliases = [deleted.clone(), legacy.clone()];
        check(one, &aliases, Decision::Refresh);
        check(&aliases, &[legacy, deleted], Decision::Apply);
        check(&[], &[], Decision::Apply);
    }

    #[test]
    fn persisted_copy_cannot_hide_changed_tombstones_in_a_reviewed_batch() {
        use super::super::Plan;
        let deleted = |raw: &str| Tombstone {
            raw: raw.into(),
            state: proto::ECloudStoragePersistState::KECloudStoragePersistStateDeleted,
            time: Some(10), size: None, sha: None,
        };
        let slot = deleted("save//slot");
        let index = deleted("save//index");
        let row = CloudConflict {
            name: "save/slot".into(), local_time: 1, cloud_time: 2, local_size: 8, cloud_size: 8,
        };
        let scan = |review: &mut Review, slots: &[Tombstone], indexes: &[Tombstone]| {
            let remote = RemoteFile { raw: row.name.clone(), sha: "b".repeat(40), time: 2, size: 8, size_reported: true };
            assert!(review.observe(&row, Path::new("save/slot"), &"a".repeat(40), &remote, None, slots));
            let companion = RemoteFile { raw: "save/index".into(), ..remote };
            review.track_transfer(Plan::Download, "save/index", Path::new("save/index"), None, Some(&companion), indexes);
        };
        let check = |slots: &[Tombstone], indexes: &[Tombstone], expected: Decision| {
            let mut old = Review::new(&target(), None, None);
            scan(&mut old, std::slice::from_ref(&slot), std::slice::from_ref(&index));
            let mut report = CloudReport { app_id: 7, conflicts: vec![row.clone()], ..Default::default() };
            let prior = old.publish(&mut report).unwrap();
            let mut now = Review::new(&target(), Some(prior), report.review.as_ref());
            scan(&mut now, slots, indexes);
            let names = [row.name.clone()];
            assert_eq!(now.decide(Mode::Sync, &names, &[]), expected);
            assert_eq!(now.decide(Mode::Sync, &[], &names), expected);
        };
        let slots = std::slice::from_ref(&slot);
        let indexes = std::slice::from_ref(&index);
        check(slots, indexes, Decision::Apply);
        check(&[], indexes, Decision::Refresh);
        check(&[Tombstone { time: Some(11), ..slot.clone() }], indexes, Decision::Refresh);
        check(&[slot.clone(), deleted(r"save\slot")], indexes, Decision::Refresh);
        check(slots, &[], Decision::Refresh);
        check(slots, &[Tombstone { time: Some(11), ..index.clone() }], Decision::Refresh);
    }

    #[test]
    fn changed_companion_metadata_requires_fresh_review_even_with_equal_digest() {
        use super::super::Plan;
        for (time, size, expected) in [(9, 4, Decision::Apply), (10, 4, Decision::Refresh), (9, 5, Decision::Refresh)] {
            let companion = |review: &mut Review, time, size| {
                let f = RemoteFile { raw: "index".into(), sha: "a".repeat(40), time, size, size_reported: true };
                review.track_transfer(Plan::Download, "index", Path::new("index"), None, Some(&f), &[]);
            };
            let (mut old, report) = first();
            companion(&mut old, 9, 4);
            let mut fresh = Review::new(&target(), Some(old), report.review.as_ref());
            companion(&mut fresh, time, size);
            add(&mut fresh, "slot", "save", "a", "b", "slot");
            assert_eq!(fresh.decide(Mode::Sync, &["slot".into()], &[]), expected);
        }
    }

    #[test]
    fn changed_uncontested_slot_cannot_ride_an_earlier_answer() {
        use super::super::Plan;
        let transfer = |review: &mut Review, version: &str| {
            let file = RemoteFile { raw: "index".into(), sha: version.repeat(40), time: 9, size: 4, size_reported: true };
            review.track_transfer(Plan::Download, "index", Path::new("index"), None, Some(&file), &[]);
        };
        for (before, after, expected) in [
            (Some("a"), Some("a"), Decision::Apply),
            (Some("a"), Some("c"), Decision::Refresh),
            (None, Some("a"), Decision::Refresh),
            (Some("a"), None, Decision::Refresh),
        ] {
            let (mut old, report) = first();
            if let Some(v) = before { transfer(&mut old, v); }
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            if let Some(v) = after { transfer(&mut now, v); }
            add(&mut now, "slot", "save", "a", "b", "slot");
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
        }
    }

    #[test]
    fn same_path_on_replaced_volume_requires_fresh_review() {
        for (scope, expected) in [("card-a", Decision::Apply), ("card-b", Decision::Refresh)] {
            let (mut old, report) = first();
            old.bind(Binding { scope: "card-a".into(), parents: Some(Vec::new()) });
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            add(&mut now, "slot", "save", "a", "b", "slot");
            now.bind(Binding { scope: scope.into(), parents: Some(Vec::new()) });
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), expected);
        }
    }

    #[test]
    fn nested_mount_swap_invalidates_the_same_conflict_bytes() {
        for (dev, ino, expected) in [(1, 32, Decision::Apply), (2, 32, Decision::Refresh), (1, 99, Decision::Refresh)] {
            let mut old = Review::new(&target(), None, None);
            let row = add(&mut old, "slot", "library/mount/save", "a", "b", "slot");
            let parents = old.parent_ids(|_| Ok((1, 32)));
            old.bind(Binding { scope: "same-roots".into(), parents });
            let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
            let issued = old.publish(&mut report);
            let mut now = Review::new(&target(), issued, report.review.as_ref());
            add(&mut now, "slot", "library/mount/save", "a", "b", "slot");
            let parents = now.parent_ids(|_| Ok((dev, ino)));
            now.bind(Binding { scope: "same-roots".into(), parents });
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), expected);
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
        }
    }

    #[test]
    fn changed_bytes_or_mapping_with_same_name_size_and_time_never_reuses_an_answer() {
        for (path, local, remote, raw) in [
            ("save", "c", "b", "slot"),
            ("save", "a", "c", "slot"),
            ("other", "a", "b", "slot"),
            ("save", "a", "b", "//slot"),
        ] {
            let (old, report) = first();
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            add(&mut now, "slot", path, local, remote, raw);
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), Decision::Refresh);
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), Decision::Refresh);
        }
    }

    #[test]
    fn a_different_owner_game_directory_prefix_or_dialog_invalidates_the_answer() {
        for index in 0..8 {
            let (old, mut report) = first();
            let mut t = target();
            match index {
                0 => t.steam_id += 1,
                1 => t.app_id += 1,
                2 => t.install_dir = "other".into(),
                3 => t.prefix_user = None,
                4 => t.steam_root = None,
                5 => report.review = None,
                6 => report.review = first().1.review,
                _ => {}
            }
            let mut now = Review::new(&t, (index != 7).then_some(old), report.review.as_ref());
            add(&mut now, "slot", "save", "a", "b", "slot");
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), Decision::Refresh);
        }
    }

    #[test]
    fn reopened_same_game_keeps_only_current_comparison_and_retry_choice() {
        let other_owner = Target { steam_id: target().steam_id + 1, ..target() };
        let scan = |target: &Target, previous, key: Option<&Arc<()>>, remote_version| {
            let mut review = Review::new(target, previous, key);
            let first = add(&mut review, "slot", "save", "a", remote_version, "slot");
            let other = add(&mut review, "other", "save2", "c", "d", "other");
            let report = CloudReport { app_id: target.app_id, conflicts: vec![first, other], ..Default::default() };
            (review, report)
        };
        let choice = ConflictChoice::PerFile { keep_local: vec!["other".into()], keep_cloud: vec!["slot".into()] };
        let apply = ResolutionPlan::Apply { keep_local: vec!["other".into()], keep_cloud: vec!["slot".into()] };

        let (closed, mut report) = scan(&target(), None, None, "b");
        assert!(closed.publish(&mut report).is_some());
        let closed_key = report.review.as_ref().unwrap().clone();

        // Same game and identical rows, but a new visit has its own receipt.
        let (reopened, mut current) = scan(&target(), None, None, "b");
        let reopened = reopened.publish(&mut current).unwrap();
        let reopened_key = current.review.as_ref().unwrap().clone();
        assert!(!Arc::ptr_eq(&closed_key, &reopened_key));
        let (late_dialog, _) = scan(&target(), Some(reopened), Some(&closed_key), "b");
        assert_eq!(late_dialog.resolve_choice(Mode::Sync, &choice), ResolutionPlan::Refresh);

        let (latest, mut current) = scan(&target(), None, None, "b");
        let latest = latest.publish(&mut current).unwrap();
        let key = current.review.as_ref().unwrap().clone();
        let (previous_account, _) = scan(&other_owner, Some(latest), Some(&key), "b");
        assert_eq!(previous_account.resolve_choice(Mode::Sync, &choice), ResolutionPlan::Refresh);

        // A valid new account review is retryable after a further scan. The
        // exact receipt alone cannot approve changed bytes with equal metadata.
        let (fresh, mut report) = scan(&other_owner, None, None, "b");
        let fresh = fresh.publish(&mut report).unwrap();
        let fresh_key = report.review.as_ref().unwrap().clone();
        let (changed, mut next) = scan(&other_owner, Some(fresh), Some(&fresh_key), "e");
        assert_eq!(changed.resolve_choice(Mode::Sync, &choice), ResolutionPlan::Refresh);
        next.review_changed = true; // The production scan marks a changed answer.
        let verified = changed.publish(&mut next).unwrap();
        let next_key = next.review.as_ref().unwrap();
        assert!(!Arc::ptr_eq(&fresh_key, next_key));

        let (retry, _) = scan(&other_owner, Some(verified), Some(next_key), "e");
        assert_eq!(retry.resolve_choice(Mode::Sync, &ConflictChoice::default()), ResolutionPlan::Cancelled);
        assert_eq!(retry.resolve_choice(Mode::Sync, &choice), apply);
    }

    #[test]
    fn vanished_or_new_conflicts_and_duplicate_names_need_fresh_review() {
        let (old, report) = first();
        let mut now = Review::new(&target(), Some(old), report.review.as_ref());
        let names = ["slot".into()];
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        add(&mut now, "slot", "save", "a", "b", "slot");
        assert_eq!(now.decide(Mode::Sync, &names, &names), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &[], &[]), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &["other".into()], &[]), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Apply);
        assert_eq!(now.decide(Mode::Sync, &[], &names), Decision::Apply);
        add(&mut now, "extra", "save2", "c", "d", "extra");
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
    }

    #[test]
    fn mixed_explicit_choices_work_only_against_the_exact_report() {
        let mut a = Review::new(&target(), None, None);
        let rows = vec![
            add(&mut a, "slot", "save", "a", "b", "slot"),
            add(&mut a, "other", "save2", "c", "d", "other"),
        ];
        let mut report = CloudReport {
            app_id: 7,
            conflicts: rows,
            ..Default::default()
        };
        let old = a.publish(&mut report);
        let mut now = Review::new(&target(), old, report.review.as_ref());
        add(&mut now, "other", "save2", "c", "d", "other");
        add(&mut now, "slot", "save", "a", "b", "slot");
        assert_eq!(now.decide(Mode::Sync, &["slot".into()], &["other".into()]), Decision::Apply);
        assert_eq!(
            now.decide(Mode::Check, &["slot".into()], &["other".into()]),
            Decision::Refresh
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn w53_real_parent_replacement_requires_a_fresh_storage_review() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("card");
        let next = tmp.path().join("replacement");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&next).unwrap();
        // Use distinct creation times even on coarse Windows filesystems.
        #[cfg(windows)]
        {
            let file = std::fs::OpenOptions::new().access_mode(0x0100)
                .custom_flags(0x0200_0000).open(&next).unwrap();
            use std::os::windows::fs::{OpenOptionsExt, FileTimesExt};
            file.set_times(std::fs::FileTimes::new().set_created(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(123456))).unwrap();
        }
        let path = dir.join("slot.sav");
        let observe = |review: &mut Review| {
            let row = add(review, "slot", path.to_str().unwrap(), "a", "b", "slot");
            review.bind_storage("same-outer-root".into());
            row
        };
        let mut original = Review::new(&target(), None, None);
        let row = observe(&mut original);
        let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
        let first = original.publish(&mut report).unwrap();
        let mut unchanged = Review::new(&target(), Some(first), report.review.as_ref());
        observe(&mut unchanged);
        assert_eq!(unchanged.decide(Mode::Sync, &["slot".into()], &[]), Decision::Apply);
        let again = unchanged.publish(&mut report).unwrap();
        std::fs::rename(&dir, tmp.path().join("original")).unwrap();
        std::fs::rename(&next, &dir).unwrap();
        let mut swapped = Review::new(&target(), Some(again), report.review.as_ref());
        observe(&mut swapped);
        assert_eq!(swapped.decide(Mode::Sync, &["slot".into()], &[]), Decision::Refresh);
        assert!(swapped.publish(&mut report).is_none());
        assert!(report.review_changed && report.review.is_none());
        assert_eq!(report.errors.last().unwrap().1, CHANGED);
    }

    #[test]
    fn inaccessible_parent_cannot_issue_a_retry_receipt() {
        use super::super::Plan;
        use std::io::ErrorKind;
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied, ErrorKind::NotADirectory] {
            let mut now = Review::new(&target(), None, None);
            let row = add(&mut now, "slot", "library/card/save", "a", "b", "slot");
            now.track_transfer(Plan::Download, "related", Path::new("library/card/other"), None, None, &[]);
            let parents = now.parent_ids(|_| Err(kind.into()));
            assert!(parents.is_none());
            now.bind(Binding { scope: "same-roots".into(), parents });
            assert_eq!(now.decide(Mode::Sync, &[], &[]), Decision::Refresh);
            let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
            assert!(now.publish(&mut report).is_none());
            assert!(report.review_changed && report.review.is_none() && report.conflicts.is_empty());
            assert!(!report.errors.is_empty());
        }
    }

    #[test]
    fn duplicate_or_changed_display_rows_cannot_publish_an_old_answer() {
        for duplicate in [true, false] {
            let mut review = Review::new(&target(), None, None);
            let one = add(&mut review, "one", "save1", "a", "b", "one");
            let mut two = add(&mut review, "two", "save2", "c", "d", "two");
            if duplicate { two = one.clone(); } else { two.local_size += 1; }
            let mut report = CloudReport { app_id: 7, conflicts: vec![one, two],
                review: Some(Arc::new(())), ..Default::default() };
            assert!(review.publish(&mut report).is_none());
            assert!(report.review.is_none() && report.review_changed && report.conflicts.is_empty());
        }
    }

    #[test]
    fn failed_or_incomplete_previews_never_issue_a_receipt() {
        let mut now = Review::new(&target(), None, None);
        let row = add(&mut now, "slot", "save", "a", "b", "slot");
        let mut report = CloudReport {
            app_id: 7,
            conflicts: vec![row.clone()],
            errors: vec![("index".into(), "read failed".into())],
            ..Default::default()
        };
        assert!(now.publish(&mut report).is_none() && report.review.is_none());
        let mut now = Review::new(&target(), None, None);
        let missing = RemoteFile {
            raw: "slot".into(),
            sha: String::new(),
            time: 2,
            size: 8,
            size_reported: true, // Digest missing, size explicitly reported.
        };
        assert!(!now.observe(&row, Path::new("save"), &"a".repeat(40), &missing, None, &[]));
        report.errors.clear();
        assert!(now.publish(&mut report).is_none() && report.review.is_none());
    }

    #[test]
    fn w50_review_missing_digest_never_authenticates_reported_zero_or_absent_size() {
        for raw_file_size in [None, Some(0), Some(8)] {
            // Decode real optional-field semantics from an in-memory wire
            // fixture: zero reported bytes and missing size are not synonyms.
            let wire = proto::CCloudAppFileInfo { raw_file_size, ..Default::default() };
            let remote = RemoteFile::from_changelist("slot".into(), &wire);
            assert!(remote.sha.is_empty());
            assert_eq!(remote.size, u64::from(raw_file_size.unwrap_or(0)));
            assert_eq!(remote.size_reported, raw_file_size.is_some());
            assert_eq!(remote.report_file("slot").reported_size(), raw_file_size.map(u64::from));

            let row = CloudConflict {
                name: "slot".into(), local_time: 1, cloud_time: remote.time,
                local_size: 8, cloud_size: remote.size,
            };
            let mut review = Review::new(&target(), None, None);
            assert!(!review.observe(&row, Path::new("save"), &"a".repeat(40), &remote, None, &[]));
            let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
            assert!(review.publish(&mut report).is_none() && report.review.is_none());
        }
    }

    #[test]
    fn changed_sync_base_and_same_named_fabricated_receipt_cannot_write() {
        let names = ["slot".into()];
        for forged in [true, false] {
            let (old, mut report) = first();
            if forged {
                report.review = Some(Arc::new(()));
            }
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            let remote = RemoteFile {
                raw: "slot".into(),
                sha: "b".repeat(40),
                time: 2,
                size: 8,
                size_reported: true,
            };
            let base = "c".repeat(40);
            assert!(now.observe(
                &report.conflicts[0],
                Path::new("save"),
                &"a".repeat(40),
                &remote,
                (!forged).then_some(&base),
                &[],
            ));
            assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        }
    }

    #[test]
    fn sd_card_swap_with_matching_filename_invalidates_conflict_receipt() {
        let names = ["slot".into()];
        let (mut old, mut report) = first();
        old.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        let old = old.publish(&mut report).expect("card A review should publish");

        // Swapping to Card B with the exact same filename, bytes, and timestamps
        // changes the bound storage identity, so the old confirmation must refresh
        // instead of overwriting or uploading Card B's saves.
        let mut swapped = Review::new(&target(), Some(old), report.review.as_ref());
        add(&mut swapped, "slot", "save", "a", "b", "slot");
        swapped.bind(Binding { scope: "card-b-scope".into(), parents: Some(vec![(0, 101, 200)]) });
        assert_eq!(swapped.decide(Mode::Sync, &[], &names), Decision::Refresh);
        assert_eq!(swapped.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        // Without explicit user choices, conflicts never auto-resolve.
        assert_eq!(swapped.decide(Mode::Sync, &[], &[]), Decision::Refresh);

        // Sanity check: when Card A stays mounted with the same binding, explicit choice applies.
        let (mut old2, mut report2) = first();
        old2.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        let old2 = old2.publish(&mut report2).expect("card A review should publish");
        let mut same_card = Review::new(&target(), Some(old2), report2.review.as_ref());
        add(&mut same_card, "slot", "save", "a", "b", "slot");
        same_card.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        assert_eq!(same_card.decide(Mode::Sync, &[], &names), Decision::Apply);
    }

    #[test]
    fn dual_side_conflict_review_exposes_both_versions_and_defaults_to_cancel_without_mutations() {
        let root = tempfile::tempdir().unwrap();
        let slot1 = root.path().join("slot1.sav");
        let slot2 = root.path().join("slot2.sav");
        let local1 = b"local-save-slot1-v2";
        let local2 = b"local-save-slot2-v2-longer";
        std::fs::write(&slot1, local1).unwrap();
        std::fs::write(&slot2, local2).unwrap();

        let (sha_local1, size_local1) = super::super::hash_local(&slot1).unwrap();
        let (sha_local2, size_local2) = super::super::hash_local(&slot2).unwrap();
        let sha_cloud1 = "1".repeat(40);
        let sha_cloud2 = "2".repeat(40);

        let mut initial = Review::new(&target(), None, None);
        let row1 = CloudConflict {
            name: "slots/slot1.sav".into(),
            local_time: 1_767_225_700,
            cloud_time: 1_767_225_600,
            local_size: size_local1,
            cloud_size: 42,
        };
        let remote1 = RemoteFile {
            raw: "slots/slot1.sav".into(),
            sha: sha_cloud1.clone(),
            time: 1_767_225_600,
            size: 42,
            size_reported: true,
        };
        let row2 = CloudConflict {
            name: "slots/slot2.sav".into(),
            local_time: 1_767_225_900,
            cloud_time: 1_767_225_800,
            local_size: size_local2,
            cloud_size: 88,
        };
        let remote2 = RemoteFile {
            raw: "slots/slot2.sav".into(),
            sha: sha_cloud2.clone(),
            time: 1_767_225_800,
            size: 88,
            size_reported: true,
        };
        assert!(initial.observe(&row1, &slot1, &sha_local1, &remote1, None, &[]));
        assert!(initial.observe(&row2, &slot2, &sha_local2, &remote2, None, &[]));

        // Dual-side summary exposes BOTH local & cloud counts, timestamps, sizes, paths, and consequences.
        let summary = initial.summary();
        assert_eq!(summary.app_id, 7);
        assert_eq!(summary.account, 17);
        assert_eq!(summary.default_choice, ConflictChoice::Cancel);
        assert_eq!(ConflictChoice::default(), ConflictChoice::Cancel);
        assert_eq!(summary.local_summary.file_count, 2);
        assert_eq!(summary.local_summary.total_bytes, size_local1 + size_local2);
        assert_eq!(summary.local_summary.oldest_timestamp, 1_767_225_700);
        assert_eq!(summary.local_summary.newest_timestamp, 1_767_225_900);
        assert_eq!(summary.cloud_summary.file_count, 2);
        assert_eq!(summary.cloud_summary.total_bytes, 42 + 88);
        assert_eq!(summary.cloud_summary.oldest_timestamp, 1_767_225_600);
        assert_eq!(summary.cloud_summary.newest_timestamp, 1_767_225_800);
        assert_eq!(summary.items.len(), 2);
        assert_eq!(summary.items[0].cloud_name, "slots/slot1.sav");
        assert_eq!(summary.items[0].local_path, slot1);
        assert_eq!(summary.items[0].local.timestamp, 1_767_225_700);
        assert_eq!(summary.items[0].local.size_bytes, size_local1);
        assert_eq!(summary.items[0].local.sha1.as_deref(), Some(sha_local1.as_str()));
        assert!(summary.items[0].local.exists);
        assert!(summary.items[0].cloud.exists);
        assert_eq!(summary.items[0].cloud.timestamp, 1_767_225_600);
        assert_eq!(summary.items[0].cloud.size_bytes, 42);
        assert_eq!(summary.items[0].cloud.sha1.as_deref(), Some(sha_cloud1.as_str()));
        assert!(summary.items[0].keep_local_consequence.contains("overwrites Steam Cloud"));
        assert!(summary.items[0].keep_cloud_consequence.contains("local backup"));
        assert!(summary.keep_local_consequence.contains("uploads them"));
        assert!(summary.keep_cloud_consequence.contains("local backup"));
        assert!(summary.cancel_consequence.contains("untouched"));

        // Publish review and verify default Cancel choice produces zero mutations.
        let mut report = CloudReport {
            app_id: 7,
            conflicts: vec![row1.clone(), row2.clone()],
            ..Default::default()
        };
        let published = initial.publish(&mut report).expect("review should publish");
        let mut answering = Review::new(&target(), Some(published), report.review.as_ref());
        assert!(answering.observe(&row1, &slot1, &sha_local1, &remote1, None, &[]));
        assert!(answering.observe(&row2, &slot2, &sha_local2, &remote2, None, &[]));

        assert_eq!(
            answering.resolve_choice(Mode::Sync, &summary.default_choice),
            ResolutionPlan::Cancelled
        );
        assert_eq!(std::fs::read(&slot1).unwrap(), local1);
        assert_eq!(std::fs::read(&slot2).unwrap(), local2);

        // Explicit KeepLocal, KeepCloud, and PerFile choices resolve against the verified review.
        assert_eq!(
            answering.resolve_choice(Mode::Sync, &ConflictChoice::KeepLocal),
            ResolutionPlan::Apply {
                keep_local: vec!["slots/slot1.sav".into(), "slots/slot2.sav".into()],
                keep_cloud: Vec::new(),
            }
        );
        assert_eq!(
            answering.resolve_choice(Mode::Sync, &ConflictChoice::KeepCloud),
            ResolutionPlan::Apply {
                keep_local: Vec::new(),
                keep_cloud: vec!["slots/slot1.sav".into(), "slots/slot2.sav".into()],
            }
        );
        assert_eq!(
            answering.resolve_choice(
                Mode::Sync,
                &ConflictChoice::PerFile {
                    keep_local: vec!["slots/slot1.sav".into()],
                    keep_cloud: vec!["slots/slot2.sav".into()],
                }
            ),
            ResolutionPlan::Apply {
                keep_local: vec!["slots/slot1.sav".into()],
                keep_cloud: vec!["slots/slot2.sav".into()],
            }
        );

        // A local-only file refuses KeepCloud so it is never deleted or overwritten.
        let mut local_only_initial = Review::new(&target(), None, None);
        let lo_row = CloudConflict {
            name: "local-only.sav".into(),
            local_time: 1_767_226_000,
            cloud_time: 0,
            local_size: size_local1,
            cloud_size: 0,
        };
        assert!(local_only_initial.observe_local(&lo_row, &slot1, &sha_local1, None, &[]));
        let lo_summary = local_only_initial.summary();
        assert_eq!(lo_summary.local_summary.file_count, 1);
        assert_eq!(lo_summary.cloud_summary.file_count, 0);
        assert!(!lo_summary.items[0].cloud.exists);
        assert!(lo_summary.items[0].keep_cloud_consequence.contains("not be deleted"));
        let mut lo_report = CloudReport {
            app_id: 7,
            conflicts: vec![lo_row.clone()],
            ..Default::default()
        };
        let lo_pub = local_only_initial.publish(&mut lo_report).unwrap();
        let mut lo_ans = Review::new(&target(), Some(lo_pub), lo_report.review.as_ref());
        assert!(lo_ans.observe_local(&lo_row, &slot1, &sha_local1, None, &[]));
        assert_eq!(
            lo_ans.resolve_choice(Mode::Sync, &ConflictChoice::KeepCloud),
            ResolutionPlan::Refresh
        );
        assert_eq!(
            lo_ans.resolve_choice(Mode::Sync, &ConflictChoice::KeepLocal),
            ResolutionPlan::Apply {
                keep_local: vec!["local-only.sav".into()],
                keep_cloud: Vec::new(),
            }
        );

        // Mixed review (remote conflict + local-only Auto-Cloud file):
        // KeepCloud and partitioned PerFile both apply cleanly while rejecting
        // explicit PerFile placement of a local-only file into keep_cloud.
        let mut mixed_initial = Review::new(&target(), None, None);
        assert!(mixed_initial.observe(&row1, &slot1, &sha_local1, &remote1, None, &[]));
        assert!(mixed_initial.observe_local(&lo_row, &slot2, &sha_local2, None, &[]));
        let mut mixed_report = CloudReport {
            app_id: 7,
            conflicts: vec![row1.clone(), lo_row.clone()],
            ..Default::default()
        };
        let mixed_pub = mixed_initial.publish(&mut mixed_report).unwrap();
        let mut mixed_ans = Review::new(&target(), Some(mixed_pub), mixed_report.review.as_ref());
        assert!(mixed_ans.observe(&row1, &slot1, &sha_local1, &remote1, None, &[]));
        assert!(mixed_ans.observe_local(&lo_row, &slot2, &sha_local2, None, &[]));

        assert_eq!(
            mixed_ans.resolve_choice(Mode::Sync, &ConflictChoice::KeepCloud),
            ResolutionPlan::Apply {
                keep_local: vec!["local-only.sav".into()],
                keep_cloud: vec!["slots/slot1.sav".into()],
            }
        );
        assert_eq!(
            mixed_ans.resolve_choice(
                Mode::Sync,
                &ConflictChoice::PerFile {
                    keep_local: vec!["local-only.sav".into()],
                    keep_cloud: vec!["slots/slot1.sav".into()],
                }
            ),
            ResolutionPlan::Apply {
                keep_local: vec!["local-only.sav".into()],
                keep_cloud: vec!["slots/slot1.sav".into()],
            }
        );
        assert_eq!(
            mixed_ans.resolve_choice(
                Mode::Sync,
                &ConflictChoice::PerFile {
                    keep_local: Vec::new(),
                    keep_cloud: vec!["slots/slot1.sav".into(), "local-only.sav".into()],
                }
            ),
            ResolutionPlan::Refresh
        );
    }

    #[test]
    fn resumed_cloud_pull_preflights_all_rollback_directories_before_first_write() {
        let temp = tempfile::tempdir().unwrap();
        let one = temp.path().join("slot1.sav");
        let two = temp.path().join("slot2.sav");
        std::fs::write(&one, b"local one").unwrap();
        std::fs::write(&two, b"local two").unwrap();
        let receipt = create_atomic_backup(&temp.path().join("rollback"), 17, 7, 1,
            [("slot1.sav", one.as_path()), ("slot2.sav", two.as_path())]).unwrap().unwrap();
        let originals: Vec<_> = receipt.entries.iter()
            .map(|e| (e.cloud_name.clone(), e.original_path.clone(), e.sha1.clone())).collect();
        let plan: Vec<_> = originals.iter().map(|(name, path, _)| PlannedTransfer {
            cloud_name: name.clone(), local_path: path.clone(), target_sha: "a".repeat(40),
        }).collect();
        let file = receipt.backup_dir.join(BACKUP_MANIFEST);
        let mut journal = RetryJournal::new(17, 7, RetryDirection::CloudWins, &plan).unwrap();
        journal.attach_backup(receipt).unwrap();
        assert!(journal.reuse_backup(&originals).unwrap());
        // Portable equivalent of losing only the second physical-directory proof.
        let mut manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        manifest["source_dirs_v1"].as_object_mut().unwrap().remove("slot2.sav").unwrap();
        std::fs::write(&file, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(journal.reuse_backup(&originals[..1]).unwrap());
        assert!(journal.reuse_backup(&originals).is_err());
        assert_eq!(std::fs::read(one).unwrap(), b"local one");
        assert_eq!(std::fs::read(two).unwrap(), b"local two");
    }

    #[test]
    fn overwrite_rechecks_rollback_payload_and_manifest_after_network_wait() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("slot.sav");
        std::fs::write(&local, b"offline").unwrap();
        let receipt = create_atomic_backup(&temp.path().join("backup"), 17, 7, 1,
            [("slot.sav", local.as_path())]).unwrap().unwrap();
        let entry = &receipt.entries[0];
        let verify = |owner, app| receipt.verify_original(owner, app, "slot.sav", &local, &entry.sha1);
        assert!(verify(17, 7).is_ok());
        assert!(verify(18, 7).is_err());
        assert!(verify(17, 8).is_err());
        let payload = receipt.backup_dir.join(&entry.backup_rel_path);
        std::fs::write(&payload, b"changed").unwrap();
        assert!(verify(17, 7).is_err(), "same-size rollback corruption must block the write");
        std::fs::write(&payload, b"offline").unwrap();
        let manifest = receipt.backup_dir.join(BACKUP_MANIFEST);
        let mut stripped: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        assert!(stripped.as_object_mut().unwrap().remove("source_dirs_v1").is_some());
        std::fs::write(&manifest, serde_json::to_vec(&stripped).unwrap()).unwrap();
        assert!(verify(17, 7).is_err(), "missing source identity cannot authorize an overwrite");
        std::fs::remove_file(manifest).unwrap();
        assert!(verify(17, 7).is_err());
        assert_eq!(std::fs::read(local).unwrap(), b"offline");
    }

    #[test]
    fn cloud_wins_creates_verifiable_backup_before_overwrite_and_aborts_fail_closed_on_backup_error() {
        let root = tempfile::tempdir().unwrap();
        let saves_dir = root.path().join("saves");
        std::fs::create_dir_all(&saves_dir).unwrap();
        let slot1 = saves_dir.join("slot1.sav");
        let profile = saves_dir.join("profile.dat");
        let local_slot1 = b"local-hero-level-50";
        let local_profile = b"local-profile-settings";
        let cloud_slot1 = b"cloud-hero-level-42";
        let cloud_profile = b"cloud-profile-settings";
        std::fs::write(&slot1, local_slot1).unwrap();
        std::fs::write(&profile, local_profile).unwrap();

        let cloud_slot1_sha = super::super::hex(&super::super::sha1(cloud_slot1));
        let cloud_profile_sha = super::super::hex(&super::super::sha1(cloud_profile));
        let plan = vec![
            PlannedTransfer {
                cloud_name: "slots/slot1.sav".into(),
                local_path: slot1.clone(),
                target_sha: cloud_slot1_sha,
            },
            PlannedTransfer {
                cloud_name: "profile.dat".into(),
                local_path: profile.clone(),
                target_sha: cloud_profile_sha,
            },
        ];

        // 1) Fail-closed when backup root cannot be used (e.g., occupied by a regular file):
        //    overwrite MUST abort before fetch or any target mutation.
        let blocked_backup_root = root.path().join("blocked-backup-root");
        std::fs::write(&blocked_backup_root, b"occupied-file").unwrap();
        let mut fail_journal = RetryJournal::new(17, 7, RetryDirection::CloudWins, &plan).unwrap();
        let mut fetch_calls = 0usize;
        let err = fail_journal
            .execute_cloud_wins(&blocked_backup_root, 1_767_225_600, &plan, |_| {
                fetch_calls += 1;
                Ok(cloud_slot1.to_vec())
            })
            .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(fetch_calls, 0, "fetch must not run if pre-overwrite backup fails");
        assert!(fail_journal.backup_receipt().is_none());
        assert_eq!(std::fs::read(&slot1).unwrap(), local_slot1);
        assert_eq!(std::fs::read(&profile).unwrap(), local_profile);

        // Invalid backup path traversal also fails closed without leaving partial backup dirs.
        let clean_backup_root = root.path().join("cloud-backups/7");
        assert!(
            create_atomic_backup(
                &clean_backup_root,
                17,
                7,
                1_767_225_600,
                [("../escape.sav", slot1.as_path())],
            )
            .is_err()
        );
        assert!(!clean_backup_root.exists());

        // 2) Valid backup root: backup MUST exist and verify BEFORE target files are modified.
        let mut journal = RetryJournal::new(17, 7, RetryDirection::CloudWins, &plan).unwrap();
        let expected_backup_dir = clean_backup_root.join("rollback-20260101-000000");
        let mut verified_before_first_write = false;
        let outcome = journal
            .execute_cloud_wins(&clean_backup_root, 1_767_225_600, &plan, |item| {
                if !verified_before_first_write {
                    // Assert target files are STILL untouched AND recoverable backup is ALREADY on disk!
                    assert_eq!(std::fs::read(&slot1).unwrap(), local_slot1);
                    assert_eq!(std::fs::read(&profile).unwrap(), local_profile);
                    let disk_receipt = BackupReceipt::load(&expected_backup_dir)
                        .expect("backup manifest must be committed before first overwrite");
                    assert_eq!(disk_receipt.entries.len(), 2);
                    assert_eq!(
                        std::fs::read(expected_backup_dir.join("files/slots/slot1.sav")).unwrap(),
                        local_slot1
                    );
                    assert_eq!(
                        std::fs::read(expected_backup_dir.join("files/profile.dat")).unwrap(),
                        local_profile
                    );
                    verified_before_first_write = true;
                }
                Ok(if item.cloud_name == "slots/slot1.sav" {
                    cloud_slot1.to_vec()
                } else {
                    cloud_profile.to_vec()
                })
            })
            .unwrap();
        assert!(verified_before_first_write);
        assert_eq!(outcome.applied_this_attempt, 2);
        assert_eq!(outcome.skipped_already_committed, 0);
        assert_eq!(outcome.total_committed, 2);
        let receipt = outcome.backup.expect("backup receipt must be returned");
        assert_eq!(receipt.backup_dir, expected_backup_dir);
        assert_eq!(receipt.timestamp, 1_767_225_600);
        assert_eq!(std::fs::read(&slot1).unwrap(), cloud_slot1);
        assert_eq!(std::fs::read(&profile).unwrap(), cloud_profile);

        // 3) Clean restore from persisted disk backup restores exact pre-overwrite local saves.
        let reloaded = BackupReceipt::load(&expected_backup_dir).unwrap();
        assert!(BackupReceipt::load_scoped(&expected_backup_dir, Some((18, 7))).unwrap().is_none());
        assert!(BackupReceipt::load_scoped(&expected_backup_dir, Some((17, 8))).unwrap().is_none());
        let mut stale = reloaded.clone();
        stale.entries[0].original_path = saves_dir.join("unexpected.sav");
        assert!(restore_from_backup(&stale).is_err());
        assert!(!saves_dir.join("unexpected.sav").exists());
        assert!(validate_restore_target(&saves_dir.join("../escaped.sav")).is_err());
        let restored = restore_from_backup(&reloaded).unwrap();
        assert_eq!(restored.restored_files, 2);
        assert_eq!(restored.backup_dir, expected_backup_dir);
        assert_eq!(std::fs::read(&slot1).unwrap(), local_slot1);
        assert_eq!(std::fs::read(&profile).unwrap(), local_profile);
    }

    #[test]
    fn interrupted_cloud_wins_and_local_wins_retry_idempotently_with_clean_rollback() {
        let root = tempfile::tempdir().unwrap();
        let saves_dir = root.path().join("saves");
        let backup_root = root.path().join("cloud-backups/7");
        std::fs::create_dir_all(&saves_dir).unwrap();
        let slot1 = saves_dir.join("slot1.sav");
        let slot2 = saves_dir.join("slot2.sav");
        let local1 = b"local-chapter-9";
        let local2 = b"local-inventory-9";
        let cloud1 = b"cloud-chapter-5";
        let cloud2 = b"cloud-inventory-5";
        std::fs::write(&slot1, local1).unwrap();
        std::fs::write(&slot2, local2).unwrap();

        let cloud_plan = vec![
            PlannedTransfer {
                cloud_name: "slots/slot1.sav".into(),
                local_path: slot1.clone(),
                target_sha: super::super::hex(&super::super::sha1(cloud1)),
            },
            PlannedTransfer {
                cloud_name: "slots/slot2.sav".into(),
                local_path: slot2.clone(),
                target_sha: super::super::hex(&super::super::sha1(cloud2)),
            },
        ];

        // --- Cloud-wins interrupted mid-batch, idempotent retry, then clean rollback ---
        let mut cloud_journal =
            RetryJournal::new(17, 7, RetryDirection::CloudWins, &cloud_plan).unwrap();
        let mut fetched_attempt1 = Vec::new();
        let err = cloud_journal
            .execute_cloud_wins(&backup_root, 1_767_225_610, &cloud_plan, |item| {
                fetched_attempt1.push(item.cloud_name.clone());
                if item.cloud_name == "slots/slot1.sav" {
                    Ok(cloud1.to_vec())
                } else {
                    Err("network interrupted".into())
                }
            })
            .unwrap_err();
        assert!(err.contains("network interrupted"));
        assert_eq!(fetched_attempt1, vec!["slots/slot1.sav", "slots/slot2.sav"]);
        assert!(cloud_journal.is_committed("slots/slot1.sav", &cloud_plan[0].target_sha));
        assert!(!cloud_journal.is_committed("slots/slot2.sav", &cloud_plan[1].target_sha));
        assert_eq!(std::fs::read(&slot1).unwrap(), cloud1);
        assert_eq!(std::fs::read(&slot2).unwrap(), local2);
        let original_backup_dir = cloud_journal.backup_receipt().unwrap().backup_dir.clone();
        let first = cloud_journal.backup_receipt().unwrap().clone();
        let mut different = first.clone();
        different.timestamp += 1;
        assert!(cloud_journal.attach_backup(first.clone()).is_ok());
        assert!(cloud_journal.attach_backup(different).is_err());
        assert!(cloud_journal.reuse_backup(&[("slots/slot2.sav".into(), slot2.clone(),
            super::super::hex(&super::super::sha1(local2)))]).unwrap());
        assert!(cloud_journal.reuse_backup(&[("slots/slot2.sav".into(), slot2.clone(),
            super::super::hex(&super::super::sha1(b"edited during outage")))]).is_err());
        assert_eq!(cloud_journal.backup_receipt(), Some(&first));


        // Retry after reconnect: slot1 is skipped (not re-fetched), slot2 completes,
        // and the ORIGINAL pre-overwrite backup is preserved intact.
        let mut fetched_attempt2 = Vec::new();
        let retry_ok = cloud_journal
            .execute_cloud_wins(&backup_root, 1_767_225_620, &cloud_plan, |item| {
                fetched_attempt2.push(item.cloud_name.clone());
                assert_eq!(item.cloud_name, "slots/slot2.sav");
                Ok(cloud2.to_vec())
            })
            .unwrap();
        assert_eq!(fetched_attempt2, vec!["slots/slot2.sav"]);
        assert_eq!(retry_ok.applied_this_attempt, 1);
        assert_eq!(retry_ok.skipped_already_committed, 1);
        assert_eq!(retry_ok.total_committed, 2);
        assert_eq!(retry_ok.backup.as_ref().unwrap().backup_dir, original_backup_dir);
        assert_eq!(std::fs::read(&slot1).unwrap(), cloud1);
        assert_eq!(std::fs::read(&slot2).unwrap(), cloud2);

        // Redundant third retry performs zero transfers and zero duplicate commits.
        let mut fetched_attempt3 = 0usize;
        let third = cloud_journal
            .execute_cloud_wins(&backup_root, 1_767_225_630, &cloud_plan, |_| {
                fetched_attempt3 += 1;
                Ok(Vec::new())
            })
            .unwrap();
        assert_eq!(fetched_attempt3, 0);
        assert_eq!(third.applied_this_attempt, 0);
        assert_eq!(third.skipped_already_committed, 2);
        assert_eq!(third.total_committed, 2);

        // Mutating the batch target SHA rejects stale retry reuse.
        let mut mutated_plan = cloud_plan.clone();
        mutated_plan[0].target_sha = "f".repeat(40);
        assert_eq!(
            cloud_journal
                .execute_cloud_wins(&backup_root, 1_767_225_640, &mutated_plan, |_| Ok(Vec::new()))
                .unwrap_err(),
            CHANGED
        );

        // Clean rollback restores BOTH saves back to exact original pre-overwrite local bytes!
        let rolled_back = cloud_journal.rollback().unwrap();
        assert_eq!(rolled_back.restored_files, 2);
        assert_eq!(rolled_back.backup_dir, original_backup_dir);
        assert_eq!(std::fs::read(&slot1).unwrap(), local1);
        assert_eq!(std::fs::read(&slot2).unwrap(), local2);

        // --- Local-wins interrupted mid-batch + idempotent retry (zero duplicate submissions) ---
        let local_plan = vec![
            PlannedTransfer {
                cloud_name: "slots/slot1.sav".into(),
                local_path: slot1.clone(),
                target_sha: super::super::hex(&super::super::sha1(local1)),
            },
            PlannedTransfer {
                cloud_name: "slots/slot2.sav".into(),
                local_path: slot2.clone(),
                target_sha: super::super::hex(&super::super::sha1(local2)),
            },
        ];
        let mut local_journal =
            RetryJournal::new(17, 7, RetryDirection::LocalWins, &local_plan).unwrap();
        let mut uploaded_first = Vec::new();
        let upload_err = local_journal
            .execute_local_wins(&local_plan, |item, bytes| {
                uploaded_first.push((item.cloud_name.clone(), bytes.to_vec()));
                if item.cloud_name == "slots/slot1.sav" {
                    Ok(())
                } else {
                    Err("upload socket reset".into())
                }
            })
            .unwrap_err();
        assert!(upload_err.contains("upload socket reset"));
        assert_eq!(uploaded_first.len(), 2);

        // Retry after reconnect: slot1 is NOT uploaded again (no duplicate commit); slot2 succeeds.
        let mut uploaded_second = Vec::new();
        let local_retry = local_journal
            .execute_local_wins(&local_plan, |item, bytes| {
                uploaded_second.push((item.cloud_name.clone(), bytes.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(uploaded_second, vec![("slots/slot2.sav".to_owned(), local2.to_vec())]);
        assert_eq!(local_retry.applied_this_attempt, 1);
        assert_eq!(local_retry.skipped_already_committed, 1);
        assert_eq!(local_retry.total_committed, 2);

        // Third retry sends zero duplicate uploads.
        let mut uploaded_third = 0usize;
        let local_third = local_journal
            .execute_local_wins(&local_plan, |_, _| {
                uploaded_third += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(uploaded_third, 0);
        assert_eq!(local_third.applied_this_attempt, 0);
        assert_eq!(local_third.skipped_already_committed, 2);
    }

    #[test]
    fn fresh_scan_recovers_whole_rollback_after_an_interrupted_download() {
        let root = tempfile::tempdir().unwrap();
        let saves = root.path().join("saves");
        let base = root.path().join("backups");
        std::fs::create_dir(&saves).unwrap();
        let a = saves.join("a.sav");
        let b = saves.join("b.sav");
        let only_here = saves.join("local.sav");
        for path in [&a, &b, &only_here] { std::fs::write(path, b"local-original").unwrap(); }
        let sha = super::super::hex(&super::super::sha1(b"remote"));
        let items = [("a.sav", &a), ("b.sav", &b)].map(|(name, path)| PlannedTransfer {
            cloud_name: name.into(), local_path: path.clone(), target_sha: sha.clone(),
        });
        let journal = base.join("retry-download-7.json");
        let mut pending = RetryJournal::new(7, 19, RetryDirection::CloudWins, &items).unwrap();
        assert!(pending.execute_cloud_wins(&base, 1_700_000_000, &items, |i|
            if i == &items[0] { Ok(b"remote".to_vec()) } else { Err("network interrupted".into()) }).is_err());
        pending.save(&journal).unwrap();

        // A fresh complete listing and disk scan agree about A; only B is left.
        let resume = |same: &[PlannedTransfer]| RetryJournal::load_or_new(
            &journal, 7, 19, RetryDirection::CloudWins, &items[1..], same,
        );
        assert!(resume(&[]).is_err(), "an unproven omitted slot cannot replace the original journal");
        let resumed = resume(&items[..1]).unwrap();
        let receipt = resumed.backup_receipt().unwrap();
        let local_hash = super::super::hex(&super::super::sha1(b"local-original"));
        assert!(receipt.covers(&[("b.sav".into(), b.clone(), local_hash)]));
        assert!(!receipt.covers(&[("b.sav".into(), b.clone(), sha)]));
        assert_eq!(std::fs::read(&a).unwrap(), b"remote");
        std::fs::write(&b, b"remote").unwrap();

        // Reject an ambiguous/changed mapping before the first overwrite.
        assert!(restore_checked(receipt, |e| if e.original_path == a { Ok(()) } else { Err(CHANGED.into()) }).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"remote");
        assert_eq!(restore_from_backup(receipt).unwrap().restored_files, 2);
        for path in [&a, &b, &only_here] { assert_eq!(std::fs::read(path).unwrap(), b"local-original"); }
        assert!(RetryJournal::load_or_new(&journal, 8, 19, RetryDirection::CloudWins, &items, &[]).is_err());
    }

    #[test]
    fn persisted_retry_journal_resumes_idempotently_after_mid_batch_crash_without_duplicate_commits() {
        let root = tempfile::tempdir().unwrap();
        let saves_dir = root.path().join("saves");
        let backup_root = root.path().join("cloud-backups/7");
        let journal_path = root.path().join("retry-journal.json");
        std::fs::create_dir_all(&saves_dir).unwrap();

        let slot1 = saves_dir.join("slot1.sav");
        let slot2 = saves_dir.join("slot2.sav");
        let local1 = b"local-slot1-before-overwrite";
        let local2 = b"local-slot2-before-overwrite";
        let cloud1 = b"cloud-slot1-target";
        let cloud2 = b"cloud-slot2-target";
        std::fs::write(&slot1, local1).unwrap();
        std::fs::write(&slot2, local2).unwrap();

        let plan = vec![
            PlannedTransfer {
                cloud_name: "slots/slot1.sav".into(),
                local_path: slot1.clone(),
                target_sha: super::super::hex(&super::super::sha1(cloud1)),
            },
            PlannedTransfer {
                cloud_name: "slots/slot2.sav".into(),
                local_path: slot2.clone(),
                target_sha: super::super::hex(&super::super::sha1(cloud2)),
            },
        ];

        let mut journal = RetryJournal::new(17, 7, RetryDirection::CloudWins, &plan).unwrap();
        assert!(!journal.is_complete(&plan));
        // Attempt 1 writes slot1, creates and verifies backup, then fails on slot2.
        assert!(
            journal
                .execute_cloud_wins(&backup_root, 1_767_225_700, &plan, |item| {
                    if item.cloud_name == "slots/slot1.sav" {
                        Ok(cloud1.to_vec())
                    } else {
                        Err("simulated crash".into())
                    }
                })
                .is_err()
        );
        journal.save(&journal_path).unwrap();

        // Simulate a crash where slot2 also finished writing to disk before journal persistence.
        std::fs::write(&slot2, cloud2).unwrap();

        // Reload journal and retry: zero re-fetches, original backup preserved, complete!
        let mut reloaded = RetryJournal::load(&journal_path).unwrap();
        let mut fetch_calls = 0usize;
        let resumed = reloaded
            .execute_cloud_wins(&backup_root, 1_767_225_710, &plan, |_| {
                fetch_calls += 1;
                Ok(Vec::new())
            })
            .unwrap();
        assert_eq!(fetch_calls, 0);
        assert_eq!(resumed.applied_this_attempt, 0);
        assert_eq!(resumed.skipped_already_committed, 2);
        assert_eq!(resumed.total_committed, 2);
        assert!(reloaded.is_complete(&plan));

        // Rollback still restores exact pre-overwrite local saves from the original backup.
        let restored = reloaded.rollback().unwrap();
        assert_eq!(restored.restored_files, 2);
        assert_eq!(std::fs::read(&slot1).unwrap(), local1);
        assert_eq!(std::fs::read(&slot2).unwrap(), local2);
    }

    #[test]
    fn s4_3_g01c_06_uncommitted_download_journal_with_untouched_originals_recovers_while_partial_overwrite_stays_protected() {
        let root = tempfile::tempdir().unwrap();
        let saves = root.path().join("saves");
        let base = root.path().join("backups");
        std::fs::create_dir(&saves).unwrap();
        let a = saves.join("a.sav");
        let b = saves.join("b.sav");
        let new_slot = saves.join("new.sav");
        std::fs::write(&a, b"local-a-orig").unwrap();
        std::fs::write(&b, b"local-b-orig").unwrap();

        let cloud_v1 = super::super::hex(&super::super::sha1(b"cloud-v1"));
        let cloud_v2 = super::super::hex(&super::super::sha1(b"cloud-v2"));
        let old_plan = vec![
            PlannedTransfer { cloud_name: "a.sav".into(), local_path: a.clone(), target_sha: cloud_v1.clone() },
            PlannedTransfer { cloud_name: "b.sav".into(), local_path: b.clone(), target_sha: cloud_v1.clone() },
            PlannedTransfer { cloud_name: "new.sav".into(), local_path: new_slot.clone(), target_sha: cloud_v1 },
        ];
        let journal_path = base.join("retry-download-7.json");
        let mut uncommitted = RetryJournal::new(7, 19, RetryDirection::CloudWins, &old_plan).unwrap();
        let receipt = create_atomic_backup(&base, 7, 19, 1_700_000_100, [("a.sav", a.as_path()), ("b.sav", b.as_path())])
            .unwrap()
            .unwrap();
        uncommitted.attach_backup(receipt).unwrap();
        uncommitted.save(&journal_path).unwrap();

        // Cloud moved to v2 while disconnected, and zero files from the old batch were written:
        // load_or_new safely adopts the fresh v2 plan instead of permanently wedging with CHANGED.
        let new_plan = vec![
            PlannedTransfer { cloud_name: "a.sav".into(), local_path: a.clone(), target_sha: cloud_v2.clone() },
            PlannedTransfer { cloud_name: "b.sav".into(), local_path: b.clone(), target_sha: cloud_v2 },
        ];
        let recovered = RetryJournal::load_or_new(
            &journal_path, 7, 19, RetryDirection::CloudWins, &new_plan, &[],
        )
        .expect("uncommitted journal with untouched originals must not wedge recovery");
        assert!(recovered.backup_receipt().is_none());

        // If a non-overwrite target was already materialized on disk before crash, fail closed!
        std::fs::write(&new_slot, b"cloud-v1").unwrap();
        assert_eq!(
            RetryJournal::load_or_new(&journal_path, 7, 19, RetryDirection::CloudWins, &new_plan, &[]).unwrap_err(),
            CHANGED
        );
        std::fs::remove_file(&new_slot).unwrap();

        // If an original file WAS already overwritten on disk before journal.save, fail closed!
        std::fs::write(&a, b"cloud-v1").unwrap();
        assert_eq!(
            RetryJournal::load_or_new(&journal_path, 7, 19, RetryDirection::CloudWins, &new_plan, &[]).unwrap_err(),
            CHANGED
        );
    }

    #[test]
    fn s4_3_completed_download_journal_and_corrupt_upload_journal_recover_without_wedging() {
        let root = tempfile::tempdir().unwrap();
        let saves = root.path().join("saves");
        let base = root.path().join("backups");
        std::fs::create_dir(&saves).unwrap();
        let a = saves.join("a.sav");
        std::fs::write(&a, b"local-v1").unwrap();

        let cloud_v1 = super::super::hex(&super::super::sha1(b"cloud-v1"));
        let cloud_v2 = super::super::hex(&super::super::sha1(b"cloud-v2"));
        let plan_v1 = vec![PlannedTransfer {
            cloud_name: "a.sav".into(),
            local_path: a.clone(),
            target_sha: cloud_v1.clone(),
        }];
        let plan_v2 = vec![PlannedTransfer {
            cloud_name: "a.sav".into(),
            local_path: a.clone(),
            target_sha: cloud_v2,
        }];

        // 1. Simulate a crash right after every download file was committed, before remove_file.
        let dl_journal_path = base.join("retry-download-7.json");
        let mut completed = RetryJournal::new(7, 19, RetryDirection::CloudWins, &plan_v1).unwrap();
        completed
            .execute_cloud_wins(&base, 1_700_000_200, &plan_v1, |_| Ok(b"cloud-v1".to_vec()))
            .unwrap();
        assert!(completed.is_complete(&plan_v1));
        completed.save(&dl_journal_path).unwrap();
        let old_backup_dir = completed.backup_receipt().unwrap().backup_dir.clone();

        // Next sync has cloud v2: load_or_new must NOT wedge permanently on the completed v1 journal,
        // and must leave the historical rollback backup intact on disk.
        let fresh_v2 = RetryJournal::load_or_new(
            &dl_journal_path, 7, 19, RetryDirection::CloudWins, &plan_v2, &[],
        )
        .expect("completed download journal must not permanently wedge future downloads");
        assert!(fresh_v2.backup_receipt().is_none());
        assert!(old_backup_dir.exists());

        // Settled cleanup removes a completed download journal cleanly.
        RetryJournal::cleanup_if_settled(
            &dl_journal_path, 7, 19, RetryDirection::CloudWins, &plan_v1,
        );
        assert!(!dl_journal_path.exists());

        // 2. Partial (incomplete) download journal must NOT be deleted by cleanup_if_settled.
        let b = saves.join("b.sav");
        std::fs::write(&b, b"local-b").unwrap();
        let two_plan = vec![
            PlannedTransfer { cloud_name: "a.sav".into(), local_path: a.clone(), target_sha: cloud_v1.clone() },
            PlannedTransfer { cloud_name: "b.sav".into(), local_path: b.clone(), target_sha: cloud_v1.clone() },
        ];
        let mut partial = RetryJournal::new(7, 19, RetryDirection::CloudWins, &two_plan).unwrap();
        assert!(partial
            .execute_cloud_wins(&base, 1_700_000_210, &two_plan, |item| {
                if item.cloud_name == "a.sav" { Ok(b"cloud-v1".to_vec()) } else { Err("drop".into()) }
            })
            .is_err());
        partial.save(&dl_journal_path).unwrap();
        RetryJournal::cleanup_if_settled(
            &dl_journal_path, 7, 19, RetryDirection::CloudWins, &two_plan[..1],
        );
        assert!(dl_journal_path.exists(), "incomplete download journal must stay protected");

        // 3. Corrupt CloudWins journal still fails closed; corrupt LocalWins journal self-heals.
        let corrupt_dl = base.join("retry-download-corrupt.json");
        std::fs::write(&corrupt_dl, b"{truncated").unwrap();
        assert!(
            RetryJournal::load_or_new(&corrupt_dl, 7, 19, RetryDirection::CloudWins, &plan_v2, &[]).is_err(),
            "corrupt download journal must fail closed to protect rollback receipt"
        );

        let corrupt_ul = base.join("retry-upload-7.json");
        std::fs::write(&corrupt_ul, b"{truncated").unwrap();
        let recovered_ul = RetryJournal::load_or_new(
            &corrupt_ul, 7, 19, RetryDirection::LocalWins, &plan_v2, &[],
        )
        .expect("corrupt upload journal carries no rollback receipt and must self-heal");
        assert!(recovered_ul.backup_receipt().is_none());
        assert!(!corrupt_ul.exists());
    }
}
