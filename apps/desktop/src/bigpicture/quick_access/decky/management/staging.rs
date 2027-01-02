//! Fail-closed staged Decky plugin package lifecycle (install, upgrade,
//! rollback preview, atomic directory swap, backup preservation, and
//! persisted state).
//!
//! Security invariants:
//! - Staging work dirs, rollback backups, and `state.json` live in a private
//!   `0700` sibling directory outside `~/homebrew/plugins/` so Decky Loader
//!   and `Inventory::scan` never observe partial or shadow plugin trees.
//! - Every source, staged copy, live target, and backup tree is verified
//!   without following symlinks (`O_NOFOLLOW | O_NONBLOCK`), with bounded
//!   depth/counts/bytes, strict manifest/package/`dist/index.js` checks, and
//!   canonical SHA-256 verification.
//! - `Odin3 NPU Power` (and any NPU-targeting identifier) is permanently
//!   read-only locked across install, upgrade, rollback, and persisted state.
//! - Any plugin version or content digest change automatically invalidates
//!   prior Always-Allow grants and tracks per-owner epoch cleanup.

use super::super::grants;
use super::super::inventory::{MAX_METADATA, MAX_PLUGINS, displayable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const ODIN3_NPU_POWER: &str = "Odin3 NPU Power";

const STATE_FORMAT_VERSION: u32 = 1;
const STATE_FILE: &str = "state.json";
const WORK_DIR: &str = "work";
const BACKUPS_DIR: &str = "backups";
const MAX_STATE_BYTES: u64 = 512 * 1024;
const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STAGE_DEPTH: usize = 16;
const MAX_STAGE_DIRS: usize = 256;
const MAX_STAGE_FILES: usize = 1024;
const MAX_STAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_BYTES: u64 = 32 * 1024 * 1024;
const MAX_STORE_CATALOG_BYTES: usize = 2 * 1024 * 1024;
// Limit the registered/painted result window, not the coverage of a fully
// downloaded finite catalog (which is already bounded by the 2 MiB body).
pub(super) const MAX_STORE_ENTRIES: usize = 256;
const DECKY_STORE_PLUGINS_URL: &str = "https://plugins.deckbrew.xyz/plugins";
const DECKY_STORE_CDN_PREFIX: &str = "https://cdn.tzatzikiweeb.moe/file/steam-deck-homebrew/versions/";
const MAX_FLAGS: usize = 32;
const MAX_CLEARED_OWNERS: usize = 64;
const TREE_DIGEST_DOMAIN: &[u8] = b"aurora.decky.stage.tree.v1\0";
const OWNER_TAG_DOMAIN: &[u8] = b"aurora.decky.stage.owner.v1\0";
#[cfg(test)]
const RENAME_EXCHANGE: libc::c_uint = 2;

static STAGE_LOCK: Mutex<()> = Mutex::new(());
static TX_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_SAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_PARTIAL_COPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_PUBLISHED_VERIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // Fail after the temporary state file has actually been created and written,
    // so the test exercises unlink and compensating swap rather than an early return.
    static FAIL_WRITTEN_STATE_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn arm_save_failure() {
    FAIL_NEXT_SAVE.with(|flag| flag.set(true));
}

#[cfg(test)]
fn take_save_failure() -> bool {
    FAIL_NEXT_SAVE.with(|flag| flag.replace(false))
}

/// Fail-closed read-only lock for `Odin3 NPU Power` and any NPU-targeting
/// plugin identifier. Mirrors `grants.rs`'s token boundary rule so ordinary
/// names like `InputPlumber` or `unpublish` remain unaffected while any
/// `Odin3 NPU Power` / `npu` / `Npu` / `NPU` variant is unconditionally locked.
pub(super) fn is_npu_locked(name: &str) -> bool {
    // Keep package-tree protection independent of any relaxation in the RPC layer.
    grants::is_npu_plugin(name) || name.trim().eq_ignore_ascii_case(ODIN3_NPU_POWER) || has_npu_token(name)
}

fn has_npu_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    for i in 0..=bytes.len() - 3 {
        if !bytes[i..i + 3].eq_ignore_ascii_case(b"npu") {
            continue;
        }
        let starts_token = i == 0
            || !bytes[i - 1].is_ascii_alphabetic()
            || (bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase())
            || (bytes[i] == b'N' && bytes[i + 1] == b'p' && bytes[i + 2] == b'u');
        let ends_token = i + 3 == bytes.len()
            || !bytes[i + 3].is_ascii_alphabetic()
            || (bytes[i + 3].is_ascii_uppercase() && bytes[i + 2].is_ascii_lowercase());
        if starts_token || ends_token {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StageError {
    ReadOnlyLocked,
    InvalidDirName,
    CorruptManifest(&'static str),
    UnsafeFileType(&'static str),
    LimitExceeded(&'static str),
    DigestMismatch,
    AlreadyInstalled,
    NotInstalled,
    PluginIdentityMismatch,
    DuplicatePluginName,
    NoChange,
    NoRollbackBackup,
    BackupMissing,
    StateCorrupt,
    PreconditionChanged,
    Io(String),
}

impl StageError {
    pub(super) fn diagnostic_kind(&self) -> &'static str {
        match self {
            Self::ReadOnlyLocked => "read_only_locked",
            Self::InvalidDirName => "invalid_dir_name",
            Self::CorruptManifest(_) => "corrupt_manifest",
            Self::UnsafeFileType(_) => "unsafe_file_type",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::DigestMismatch => "digest_mismatch",
            Self::AlreadyInstalled => "already_installed",
            Self::NotInstalled => "not_installed",
            Self::PluginIdentityMismatch => "plugin_identity_mismatch",
            Self::DuplicatePluginName => "duplicate_plugin_name",
            Self::NoChange => "no_change",
            Self::NoRollbackBackup => "no_rollback_backup",
            Self::BackupMissing => "backup_missing",
            Self::StateCorrupt => "state_corrupt",
            Self::PreconditionChanged => "precondition_changed",
            Self::Io(_) => "io_error",
        }
    }

    pub(super) fn safe_reason(&self) -> &'static str {
        match self {
            Self::CorruptManifest(reason)
            | Self::UnsafeFileType(reason)
            | Self::LimitExceeded(reason) => reason,
            Self::Io(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("permission denied")
                    || lower.contains("eacces")
                    || lower.contains("os error 13")
                {
                    "permission_denied"
                } else if lower.contains("read-only file system")
                    || lower.contains("erofs")
                    || lower.contains("os error 30")
                {
                    "read_only_fs"
                } else if lower.contains("cross-device")
                    || lower.contains("exdev")
                    || lower.contains("os error 18")
                {
                    "cross_device_link"
                } else if lower.contains("timed out") || lower.contains("timeout") {
                    "timed_out"
                } else if lower.contains("no such file")
                    || lower.contains("not found")
                    || lower.contains("os error 2")
                {
                    "not_found"
                } else if lower.contains("already exists") || lower.contains("os error 17") {
                    "already_exists"
                } else {
                    "io_other"
                }
            }
            _ => self.diagnostic_kind(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Install,
    Upgrade,
    Rollback,
    Uninstall,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PackageIdentity {
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub root: bool,
    pub author: Option<String>,
    pub sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BackupRecord {
    pub backup_id: String,
    pub dir_name: String,
    pub identity: PackageIdentity,
    pub created_unix_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PluginRecord {
    pub plugin_name: String,
    pub dir_name: String,
    pub active: PackageIdentity,
    pub backup: Option<BackupRecord>,
    pub transition_count: u64,
    pub grant_epoch: u64,
    pub pending_grant_invalidation: bool,
    #[serde(default)]
    pub cleared_owner_epochs: BTreeMap<String, u64>,
    pub updated_unix_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StagingState {
    pub format: u32,
    pub plugins: BTreeMap<String, PluginRecord>,
}

impl StagingState {
    fn empty() -> Self {
        Self {
            format: STATE_FORMAT_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagePreview {
    pub operation: Operation,
    pub plugin_name: String,
    pub dir_name: String,
    pub current: Option<PackageIdentity>,
    pub target: PackageIdentity,
    pub will_create_backup: bool,
    pub will_invalidate_grants: bool,
    pub requests_root: bool,
    pub root_escalated: bool,
}

impl StagePreview {
    /// Review and commit must cover both package identities, not just the displayed label.
    pub(super) fn touches_protected_package(&self) -> bool {
        is_npu_locked(&self.plugin_name) || is_npu_locked(&self.dir_name)
            || is_npu_locked(&self.target.name)
            || self.current.as_ref().is_some_and(|p| is_npu_locked(&p.name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GrantInvalidation {
    NotRequired,
    Cleared { revoked: usize },
    Incomplete { revoked: usize, failed: usize },
    DeferredNoOwner,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CommitOutcome {
    pub operation: Operation,
    pub plugin_name: String,
    pub dir_name: String,
    pub active: PackageIdentity,
    pub backup: Option<BackupRecord>,
    pub grants: GrantInvalidation,
}

// Ephemeral: obtained under the commit lock, never serialized or reconstructed on restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DiskGeneration { transition: u64, grant_epoch: u64 }

impl DiskGeneration {
    #[cfg(test)]
    fn matches(self, current: Option<&PluginRecord>) -> bool {
        current.is_some_and(|r| r.transition_count == self.transition && r.grant_epoch == self.grant_epoch)
    }

    #[cfg(test)]
    pub(super) fn matches_published(self, state: &StagingState, expected: &CommitOutcome) -> bool {
        let current = state.plugins.get(&expected.plugin_name);
        self.matches(current) && current.is_some_and(|r| {
            r.dir_name == expected.dir_name && r.active == expected.active
                && r.backup == expected.backup && !r.pending_grant_invalidation
        })
    }

    #[cfg(test)]
    pub(super) fn matches_record(self, current: &PluginRecord) -> bool {
        self.matches(Some(current))
    }

    #[cfg(test)]
    pub(super) fn stale_for_test(mut self, grant_epoch: bool) -> Self {
        if grant_epoch {
            self.grant_epoch = self.grant_epoch.checked_sub(1).unwrap();
        } else {
            self.transition = self.transition.checked_sub(1).unwrap();
        }
        self
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiskRecovery { Unconfirmed, Restored, RestoredGrantsPending }

#[cfg(test)]
impl CommitOutcome {
    fn restores_exact_files(&self, failed: &Self) -> bool {
        failed.operation == Operation::Upgrade && self.operation == Operation::Rollback
            && self.plugin_name == failed.plugin_name && self.dir_name == failed.dir_name
            && !is_npu_locked(&self.plugin_name) && !is_npu_locked(&self.dir_name)
            && failed.backup.as_ref().is_some_and(|b| {
                b.dir_name == self.dir_name && b.identity.name == self.plugin_name
                    && b.identity == self.active
            })
    }

    fn confirms_failed_upgrade(&self, failed: &Self) -> bool {
        self.restores_exact_files(failed)
            && matches!(self.grants, GrantInvalidation::NotRequired | GrantInvalidation::Cleared { .. })
    }

    fn disk_recovery(&self, failed: &Self) -> DiskRecovery {
        if self.confirms_failed_upgrade(failed) { DiskRecovery::Restored }
        else if self.restores_exact_files(failed) { DiskRecovery::RestoredGrantsPending }
        else { DiskRecovery::Unconfirmed }
    }
}

/// Abstraction over the Always-Allow grants store so commit/reconcile logic
/// can execute against both the live per-owner store and isolated unit tests.
pub(super) trait GrantStore {
    fn list(&self, owner: u64) -> Option<Vec<grants::Entry>>;
    fn revoke_outcome(&self, owner: u64, id: &str) -> grants::RevokeOutcome;
}

pub(super) struct LiveGrantStore;

impl GrantStore for LiveGrantStore {
    fn list(&self, owner: u64) -> Option<Vec<grants::Entry>> {
        grants::list(owner)
    }

    fn revoke_outcome(&self, owner: u64, id: &str) -> grants::RevokeOutcome {
        grants::revoke_outcome(owner, id)
    }
}

/// Non-cloneable staged plan owned by a confirmation review. Dropping without
/// committing removes the private staged copy automatically.
pub(super) struct StagedPlan {
    preview: StagePreview,
    plugins_root: PathBuf,
    staging_root: PathBuf,
    staged_dir: Option<PathBuf>,
    backup_id: Option<String>,
    generation: Option<u64>,
    live_id: Option<(u64, u64)>,
}

fn next_review_generations(current: Option<&PluginRecord>, expected: Option<u64>) -> Result<(u64, u64), StageError> {
    if current.map(|r| r.transition_count) != expected { return Err(StageError::PreconditionChanged); }
    let transition = current.map_or(0, |r| r.transition_count).checked_add(1).ok_or(StageError::StateCorrupt)?;
    let epoch = current.map_or(0, |r| r.grant_epoch).checked_add(1).ok_or(StageError::StateCorrupt)?;
    Ok((transition, epoch))
}

fn dir_id(path: &Path) -> Result<(u64, u64), StageError> {
    let meta = fs::symlink_metadata(path).map_err(io_err)?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err(StageError::PreconditionChanged); }
    Ok((meta.dev(), meta.ino()))
}

// The inode identifies the displaced directory, not its current contents.
#[cfg(test)]
fn check_restore_receipt(
    actual_id: (u64, u64), expected_id: Option<(u64, u64)>,
    actual: &PackageIdentity, expected: Option<&PackageIdentity>,
) -> Result<(), StageError> {
    if Some(actual_id) != expected_id { return Err(StageError::PreconditionChanged); }
    if Some(actual) != expected { return Err(StageError::DigestMismatch); }
    Ok(())
}

// Respect an intentionally read-only plugin directory even when a privileged
// loader could exchange its directory entry using only the parent's permissions.
fn check_upgrade_write_mode(mode: u32) -> Result<(), StageError> {
    if mode & 0o222 == 0 {
        return Err(io_err(io::Error::from(ErrorKind::PermissionDenied)));
    }
    Ok(())
}

#[cfg(test)]
fn verify_displaced(path: &Path, id: Option<(u64, u64)>, identity: Option<&PackageIdentity>) -> Result<(), StageError> {
    let before = dir_id(path)?;
    let actual = inspect_package_dir(path)?;
    check_restore_receipt(before, id, &actual, identity)?;
    if dir_id(path)? != before { return Err(StageError::PreconditionChanged); }
    Ok(())
}

impl Drop for StagedPlan {
    fn drop(&mut self) {
        if let Some(dir) = self.staged_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Non-cloneable transaction state prepared for official `PluginLoader v3.3.1`
/// WebSocket lifecycle execution. Owns temporary verified canonical ZIP bytes
/// in `.aurora-stage/work/` and any pre-created rollback backup in
/// `.aurora-stage/backups/` so failures/drops clean up safely without losing
/// backups after a live Loader write has been dispatched.
pub(super) struct PreparedLoaderTx {
    operation: Operation,
    plugin_name: String,
    dir_name: String,
    plugins_root: PathBuf,
    staging_root: PathBuf,
    current: Option<PackageIdentity>,
    target: PackageIdentity,
    will_invalidate_grants: bool,
    generation: Option<u64>,
    staged_dir: Option<PathBuf>,
    artifact_zip: Option<PathBuf>,
    artifact_uri: Option<String>,
    zip_sha256: Option<String>,
    staged_backup: Option<(BackupRecord, PathBuf)>,
    existing_backup_id: Option<String>,
    preserve_backup_on_drop: bool,
    committed: bool,
}

impl Drop for PreparedLoaderTx {
    fn drop(&mut self) {
        if let Some(zip_path) = self.artifact_zip.take() {
            let _ = fs::remove_file(zip_path);
        }
        if let Some(dir) = self.staged_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
        if !self.committed
            && !self.preserve_backup_on_drop
            && let Some((_, backup_dir)) = self.staged_backup.take()
        {
            let _ = fs::remove_dir_all(backup_dir);
        }
    }
}

impl PreparedLoaderTx {
    pub(super) fn operation(&self) -> Operation {
        self.operation
    }

    pub(super) fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    pub(super) fn dir_name(&self) -> &str {
        &self.dir_name
    }

    pub(super) fn target(&self) -> &PackageIdentity {
        &self.target
    }

    pub(super) fn mark_loader_dispatched(&mut self) {
        self.preserve_backup_on_drop = true;
    }

    pub(super) fn to_verified_loader_artifact(
        &self,
    ) -> Result<super::super::loader::manage::VerifiedStageArtifact, StageError> {
        use super::super::loader::{manage::StageLoaderOp, standard::InstallType};
        let (operation, install_type) = match self.operation {
            Operation::Install => (StageLoaderOp::Install, InstallType::Install),
            Operation::Upgrade => (StageLoaderOp::Upgrade, InstallType::Update),
            Operation::Rollback => (StageLoaderOp::Rollback, InstallType::Reinstall),
            Operation::Uninstall => return Err(StageError::PreconditionChanged),
        };
        let artifact_uri = self
            .artifact_uri
            .clone()
            .ok_or(StageError::PreconditionChanged)?;
        let zip_sha256 = self
            .zip_sha256
            .clone()
            .ok_or(StageError::PreconditionChanged)?;
        Ok(super::super::loader::manage::VerifiedStageArtifact {
            operation,
            plugin_name: self.plugin_name.clone(),
            dir_name: self.dir_name.clone(),
            version: self.target.version.clone(),
            source_version: self.current.as_ref().map(|c| c.version.clone()),
            artifact_uri,
            zip_sha256,
            tree_sha256: self.target.sha256.clone(),
            install_type,
        })
    }

    /// Independent post-Loader readback against the live `plugins/` tree on disk.
    pub(super) fn verify_live_disk_post_loader(&self) -> Result<(), StageError> {
        verify_plugins_root(&self.plugins_root)?;
        let live_dir = self.plugins_root.join(&self.dir_name);
        if self.operation == Operation::Uninstall {
            match fs::symlink_metadata(&live_dir) {
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Ok(_) => return Err(StageError::PreconditionChanged),
                Err(err) => return Err(io_err(err)),
            }
            match find_live_plugin_dir(&self.plugins_root, &self.plugin_name) {
                Err(StageError::NotInstalled) => return Ok(()),
                Ok(_) => return Err(StageError::PreconditionChanged),
                Err(err) => return Err(err),
            }
        }
        match fs::symlink_metadata(&live_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StageError::UnsafeFileType("live plugin directory"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
            Err(err) => return Err(io_err(err)),
        }
        check_live_not_npu_locked(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;
        if live_identity != self.target {
            return Err(StageError::DigestMismatch);
        }
        if let Some((backup, backup_dir)) = &self.staged_backup {
            let backup_identity = inspect_package_dir(backup_dir)?;
            if backup_identity != backup.identity {
                return Err(StageError::DigestMismatch);
            }
        }
        Ok(())
    }

    /// Verify live disk bytes match the confirmed target (or absence on Uninstall),
    /// revoke prior Always-Allow grants with readback, and atomically persist the
    /// `.aurora-stage/state.json` ledger + rollback backup metadata.
    pub(super) fn finalize_after_loader(
        mut self,
        owner: Option<u64>,
        grant_store: &impl GrantStore,
    ) -> Result<(CommitOutcome, DiskGeneration), StageError> {
        self.preserve_backup_on_drop = true;
        if is_npu_locked(&self.plugin_name)
            || is_npu_locked(&self.dir_name)
            || is_npu_locked(&self.target.name)
        {
            return Err(StageError::ReadOnlyLocked);
        }
        self.verify_live_disk_post_loader()?;

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;

        let mut state = load_state_locked(&locked.dir)?;
        let current = state.plugins.get(&self.plugin_name);
        let (transition_count, grant_epoch) = next_review_generations(current, self.generation)?;
        let mut cleared_owner_epochs = current
            .map(|r| r.cleared_owner_epochs.clone())
            .unwrap_or_default();

        let (grants_report, pending_grant_invalidation) = if self.will_invalidate_grants {
            match owner.filter(|&id| id != 0) {
                Some(owner_id) => {
                    let report = invalidate_plugin_grants(owner_id, &self.plugin_name, grant_store);
                    match report {
                        GrantInvalidation::Cleared { .. } | GrantInvalidation::NotRequired => {
                            record_owner_epoch(&mut cleared_owner_epochs, owner_id, grant_epoch);
                            (report, false)
                        }
                        GrantInvalidation::Incomplete { .. } | GrantInvalidation::DeferredNoOwner => {
                            (report, true)
                        }
                    }
                }
                None => (GrantInvalidation::DeferredNoOwner, true),
            }
        } else {
            (GrantInvalidation::NotRequired, false)
        };

        let created_backup = self.staged_backup.as_ref().map(|(rec, _)| rec.clone());
        if self.operation == Operation::Uninstall {
            state.plugins.remove(&self.plugin_name);
        } else {
            let updated_record = PluginRecord {
                plugin_name: self.plugin_name.clone(),
                dir_name: self.dir_name.clone(),
                active: self.target.clone(),
                backup: created_backup.clone(),
                transition_count,
                grant_epoch,
                pending_grant_invalidation,
                cleared_owner_epochs,
                updated_unix_secs: now_unix_secs(),
            };
            state.plugins.insert(self.plugin_name.clone(), updated_record);
        }

        save_state_locked(&locked.dir, &state)?;
        self.committed = true;

        if let Some(old_id) = self.existing_backup_id.take() {
            let keep_new = created_backup
                .as_ref()
                .is_some_and(|backup| backup.backup_id == old_id);
            if !keep_new {
                let old_backup = self.staging_root.join(BACKUPS_DIR).join(old_id);
                let _ = fs::remove_dir_all(old_backup);
            }
        }
        if let Some(zip_path) = self.artifact_zip.take() {
            let _ = fs::remove_file(zip_path);
        }
        if let Some(dir) = self.staged_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }

        Ok((
            CommitOutcome {
                operation: self.operation,
                plugin_name: self.plugin_name.clone(),
                dir_name: self.dir_name.clone(),
                active: self.target.clone(),
                backup: created_backup,
                grants: grants_report,
            },
            DiskGeneration {
                transition: transition_count,
                grant_epoch,
            },
        ))
    }
}

impl StagedPlan {
    #[cfg(test)]
    pub(super) fn lifecycle(&self) -> PluginLifecycle {
        PluginLifecycle {
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
        }
    }

    pub(super) fn preview(&self) -> &StagePreview {
        &self.preview
    }

    /// Prepare an immutable, cryptographically verified canonical ZIP artifact
    /// (and verified rollback backup on Upgrade) strictly inside user-owned
    /// `0700` `.aurora-stage/` for execution by root `PluginLoader v3.3.1`.
    /// Never writes into `plugins_root` directly from UID 1000.
    pub(super) fn prepare_loader_transaction(mut self) -> Result<PreparedLoaderTx, StageError> {
        if self.preview.touches_protected_package() {
            return Err(StageError::ReadOnlyLocked);
        }
        if !valid_dir_name(&self.preview.dir_name) {
            return Err(StageError::InvalidDirName);
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let state = load_state_locked(&locked.dir)?;
        let current = state.plugins.get(&self.preview.plugin_name);
        let _ = next_review_generations(current, self.generation)?;
        let existing_backup_id = current
            .and_then(|record| record.backup.as_ref())
            .map(|backup| backup.backup_id.clone());

        let live_dir = self.plugins_root.join(&self.preview.dir_name);
        let previous_id = if self.preview.operation == Operation::Install {
            None
        } else {
            Some(dir_id(&live_dir)?)
        };
        if previous_id != self.live_id {
            return Err(StageError::PreconditionChanged);
        }

        let mut staged_backup: Option<(BackupRecord, PathBuf)> = None;
        let (artifact_zip, artifact_uri, zip_sha256) = match self.preview.operation {
            Operation::Install => {
                match fs::symlink_metadata(&live_dir) {
                    Ok(_) => return Err(StageError::AlreadyInstalled),
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => return Err(io_err(err)),
                }
                ensure_no_duplicate_name(&self.plugins_root, &self.preview.target.name, None)?;
                let staged_dir = self
                    .staged_dir
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                if inspect_package_dir(staged_dir)? != self.preview.target {
                    return Err(StageError::DigestMismatch);
                }
                let zip_path = self
                    .staging_root
                    .join(WORK_DIR)
                    .join(format!("{}.zip", unique_token("tx")));
                let sha = build_canonical_verified_zip(
                    staged_dir,
                    &self.preview.dir_name,
                    &self.preview.target,
                    &zip_path,
                )?;
                let uri = canonical_stage_zip_uri(&zip_path)?;
                (Some(zip_path), Some(uri), Some(sha))
            }
            Operation::Upgrade => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if live_identity.name != self.preview.target.name {
                    return Err(StageError::PluginIdentityMismatch);
                }
                ensure_no_duplicate_name(
                    &self.plugins_root,
                    &self.preview.target.name,
                    Some(&self.preview.dir_name),
                )?;
                for dir in [&live_dir, &self.staging_root.join(BACKUPS_DIR)] {
                    check_upgrade_write_mode(fs::symlink_metadata(dir).map_err(io_err)?.mode())?;
                }
                let staged_dir = self
                    .staged_dir
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                if inspect_package_dir(staged_dir)? != self.preview.target {
                    return Err(StageError::DigestMismatch);
                }

                // Preserve an immutable verified backup of the current live
                // version strictly inside user-owned `.aurora-stage/backups/`
                // BEFORE any Loader RPC is dispatched.
                let new_backup_id = unique_token("bak");
                let backup_dir = self.staging_root.join(BACKUPS_DIR).join(&new_backup_id);
                let verified_backup = stage_verified_tree(&live_dir, &backup_dir, expected_current)?;
                sync_dir_best_effort(&self.staging_root.join(BACKUPS_DIR));
                let mut backup_guard = WorkDirGuard(Some(backup_dir.clone()));

                let zip_path = self
                    .staging_root
                    .join(WORK_DIR)
                    .join(format!("{}.zip", unique_token("tx")));
                let sha = build_canonical_verified_zip(
                    staged_dir,
                    &self.preview.dir_name,
                    &self.preview.target,
                    &zip_path,
                )?;
                let uri = canonical_stage_zip_uri(&zip_path).inspect_err(|_| {
                    let _ = fs::remove_file(&zip_path);
                })?;

                backup_guard.0.take();
                let record = BackupRecord {
                    backup_id: new_backup_id,
                    dir_name: self.preview.dir_name.clone(),
                    identity: verified_backup,
                    created_unix_secs: now_unix_secs(),
                };
                staged_backup = Some((record, backup_dir));
                (Some(zip_path), Some(uri), Some(sha))
            }
            Operation::Rollback => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                let expected_backup_id = self
                    .backup_id
                    .as_deref()
                    .ok_or(StageError::NoRollbackBackup)?;
                let existing = current
                    .and_then(|record| record.backup.as_ref())
                    .ok_or(StageError::NoRollbackBackup)?;
                if existing.backup_id != expected_backup_id
                    || existing.identity != self.preview.target
                {
                    return Err(StageError::PreconditionChanged);
                }
                let backup_path = self.staging_root.join(BACKUPS_DIR).join(expected_backup_id);
                if inspect_package_dir(&backup_path)? != existing.identity {
                    return Err(StageError::DigestMismatch);
                }
                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if live_identity.name != self.preview.target.name {
                    return Err(StageError::PluginIdentityMismatch);
                }
                let staged_dir = self
                    .staged_dir
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                if inspect_package_dir(staged_dir)? != self.preview.target {
                    return Err(StageError::DigestMismatch);
                }
                let zip_path = self
                    .staging_root
                    .join(WORK_DIR)
                    .join(format!("{}.zip", unique_token("tx")));
                let sha = build_canonical_verified_zip(
                    staged_dir,
                    &self.preview.dir_name,
                    &self.preview.target,
                    &zip_path,
                )?;
                let uri = canonical_stage_zip_uri(&zip_path).inspect_err(|_| {
                    let _ = fs::remove_file(&zip_path);
                })?;
                (Some(zip_path), Some(uri), Some(sha))
            }
            Operation::Uninstall => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                match fs::symlink_metadata(&live_dir) {
                    Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                        return Err(StageError::UnsafeFileType("live plugin directory"));
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
                    Err(err) => return Err(io_err(err)),
                }
                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if is_npu_locked(&live_identity.name) {
                    return Err(StageError::ReadOnlyLocked);
                }
                (None, None, None)
            }
        };

        Ok(PreparedLoaderTx {
            operation: self.preview.operation,
            plugin_name: self.preview.plugin_name.clone(),
            dir_name: self.preview.dir_name.clone(),
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
            current: self.preview.current.clone(),
            target: self.preview.target.clone(),
            will_invalidate_grants: self.preview.will_invalidate_grants,
            generation: self.generation,
            staged_dir: self.staged_dir.take(),
            artifact_zip,
            artifact_uri,
            zip_sha256,
            staged_backup,
            existing_backup_id,
            preserve_backup_on_drop: false,
            committed: false,
        })
    }

    #[cfg(test)]
    pub(super) fn commit_with_grants(self, owner: Option<u64>, grant_store: &impl GrantStore) -> Result<CommitOutcome, StageError> {
        self.commit_bound(owner, grant_store, None).map(|(outcome, _)| outcome)
    }

    #[cfg(test)]
    pub(super) fn commit_witnessed_for_test(
        self, owner: Option<u64>, grant_store: &impl GrantStore,
    ) -> Result<(CommitOutcome, DiskGeneration), StageError> {
        self.commit_bound(owner, grant_store, None)
    }

    #[cfg(test)]
    fn commit_bound(
        mut self, owner: Option<u64>, grant_store: &impl GrantStore, expected: Option<DiskGeneration>,
    ) -> Result<(CommitOutcome, DiskGeneration), StageError> {
        if self.preview.touches_protected_package() {
            return Err(StageError::ReadOnlyLocked);
        }
        if !valid_dir_name(&self.preview.dir_name) {
            return Err(StageError::InvalidDirName);
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let mut state = load_state_locked(&locked.dir)?;
        let current = state.plugins.get(&self.preview.plugin_name);
        if expected.is_some_and(|witness| !witness.matches(current)) {
            return Err(StageError::PreconditionChanged);
        }
        let (transition_count, grant_epoch) = next_review_generations(current, self.generation)?;
        let staged_identity = if self.preview.operation == Operation::Uninstall {
            self.preview.target.clone()
        } else {
            let staged_dir = self
                .staged_dir
                .as_ref()
                .ok_or(StageError::PreconditionChanged)?;
            let identity = inspect_package_dir(staged_dir)?;
            if identity != self.preview.target {
                return Err(StageError::DigestMismatch);
            }
            if is_npu_locked(&identity.name) {
                return Err(StageError::ReadOnlyLocked);
            }
            identity
        };

        let live_dir = self.plugins_root.join(&self.preview.dir_name);
        let candidate_id = self.staged_dir.as_deref().map(&dir_id).transpose()?;
        let previous_id = if self.preview.operation == Operation::Install { None } else { Some(dir_id(&live_dir)?) };
        if previous_id != self.live_id { return Err(StageError::PreconditionChanged); }
        let superseded_backup_id = state
            .plugins
            .get(&self.preview.plugin_name)
            .and_then(|record| record.backup.as_ref())
            .map(|record| record.backup_id.clone());
        // Tracks how to restore the live plugin tree if persisting state fails
        // after the directory swap/rename already mutated the plugins root.
        enum Undo {
            RemoveLive,
            RestoreLive(PathBuf),
            SwapBackup(PathBuf),
            SwapDisplaced(PathBuf),
        }
        let (undo, displaced_dir, created_backup) = match self.preview.operation {
            Operation::Install => {
                match fs::symlink_metadata(&live_dir) {
                    Ok(_) => return Err(StageError::AlreadyInstalled),
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => return Err(io_err(err)),
                }
                ensure_no_duplicate_name(&self.plugins_root, &staged_identity.name, None)?;
                let staged_owned = self.staged_dir.take().ok_or(StageError::PreconditionChanged)?;
                rename_noreplace(&staged_owned, &live_dir).map_err(|err| {
                    let _ = fs::remove_dir_all(&staged_owned);
                    io_err(err)
                })?;
                sync_dir_best_effort(&self.plugins_root);
                (Undo::RemoveLive, None, None)
            }
            Operation::Upgrade => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if live_identity.name != staged_identity.name {
                    return Err(StageError::PluginIdentityMismatch);
                }
                ensure_no_duplicate_name(
                    &self.plugins_root,
                    &staged_identity.name,
                    Some(&self.preview.dir_name),
                )?;

                for dir in [&self.plugins_root, &live_dir, &self.staging_root.join(BACKUPS_DIR)] {
                    check_upgrade_write_mode(fs::symlink_metadata(dir).map_err(io_err)?.mode())?;
                }
                let new_backup_id = unique_token("bak");
                let backup_dir = self.staging_root.join(BACKUPS_DIR).join(&new_backup_id);
                let staged_owned = self.staged_dir.take().ok_or(StageError::PreconditionChanged)?;

                if let Err(err) = atomic_swap_dirs(&staged_owned, &live_dir) {
                    let _ = fs::remove_dir_all(&staged_owned);
                    return Err(err);
                }
                // `staged_owned` now holds the displaced previous live plugin.
                if let Err(err) = rename_noreplace(&staged_owned, &backup_dir) {
                    // Restore the previous live plugin in place. Only delete the
                    // staged copy once the displaced tree is safely moved back.
                    verify_displaced(&staged_owned, previous_id, Some(expected_current))?;
                    if Some(dir_id(&live_dir)?) != candidate_id {
                        return Err(StageError::PreconditionChanged);
                    }
                    atomic_swap_dirs(&staged_owned, &live_dir)?;
                    fs::remove_dir_all(&staged_owned).map_err(io_err)?;
                    sync_dir_best_effort(&self.plugins_root);
                    return Err(io_err(err));
                }
                sync_dir_best_effort(&self.plugins_root);
                sync_dir_best_effort(&self.staging_root.join(BACKUPS_DIR));

                let created = BackupRecord {
                    backup_id: new_backup_id,
                    dir_name: self.preview.dir_name.clone(),
                    identity: live_identity,
                    created_unix_secs: now_unix_secs(),
                };
                (Undo::SwapBackup(backup_dir), None, Some(created))
            }
            Operation::Rollback => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                let expected_backup_id = self
                    .backup_id
                    .as_deref()
                    .ok_or(StageError::NoRollbackBackup)?;
                let existing = state
                    .plugins
                    .get(&self.preview.plugin_name)
                    .and_then(|record| record.backup.as_ref())
                    .ok_or(StageError::NoRollbackBackup)?;
                if existing.backup_id != expected_backup_id || existing.identity != staged_identity {
                    return Err(StageError::PreconditionChanged);
                }
                let backup_path = self.staging_root.join(BACKUPS_DIR).join(expected_backup_id);
                if inspect_package_dir(&backup_path)? != existing.identity {
                    return Err(StageError::DigestMismatch);
                }

                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if live_identity.name != staged_identity.name {
                    return Err(StageError::PluginIdentityMismatch);
                }

                let staged_owned = self.staged_dir.take().ok_or(StageError::PreconditionChanged)?;
                if let Err(err) = atomic_swap_dirs(&staged_owned, &live_dir) {
                    let _ = fs::remove_dir_all(&staged_owned);
                    return Err(err);
                }
                // `staged_owned` now holds the displaced version being rolled
                // back from; retain it until the new state is durable.
                sync_dir_best_effort(&self.plugins_root);
                let undo = Undo::SwapDisplaced(staged_owned.clone());
                (undo, Some(staged_owned), None)
            }
            Operation::Uninstall => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or(StageError::PreconditionChanged)?;
                match fs::symlink_metadata(&live_dir) {
                    Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                        return Err(StageError::UnsafeFileType("live plugin directory"));
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
                    Err(err) => return Err(io_err(err)),
                }
                check_live_not_npu_locked(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(StageError::PreconditionChanged);
                }
                if is_npu_locked(&live_identity.name) {
                    return Err(StageError::ReadOnlyLocked);
                }
                let displaced = self.staging_root.join(WORK_DIR).join(unique_token("uninstall"));
                rename_noreplace(&live_dir, &displaced).map_err(io_err)?;
                sync_dir_best_effort(&self.plugins_root);
                let undo = Undo::RestoreLive(displaced.clone());
                (undo, Some(displaced), None)
            }
        };

        // Both directory receipts belong to this transaction. Never recursively
        // remove a live name, overwrite a newly installed sibling, or compensate
        // using an unverified replacement at a remembered path.
        let compensate = || -> Result<(), StageError> {
            if let Some(id) = candidate_id && dir_id(&live_dir)? != id {
                return Err(StageError::PreconditionChanged);
            }
            match &undo {
                Undo::RemoveLive => {
                    let private = self.staging_root.join(WORK_DIR).join(unique_token("aborted-install"));
                    rename_noreplace(&live_dir, &private).map_err(io_err)?;
                    fs::remove_dir_all(&private).map_err(io_err)?;
                }
                Undo::RestoreLive(displaced) => {
                    verify_displaced(displaced, previous_id, self.preview.current.as_ref())?;
                    rename_noreplace(displaced, &live_dir).map_err(io_err)?;
                }
                Undo::SwapBackup(displaced) | Undo::SwapDisplaced(displaced) => {
                    verify_displaced(displaced, previous_id, self.preview.current.as_ref())?;
                    atomic_swap_dirs(displaced, &live_dir)?;
                    fs::remove_dir_all(displaced).map_err(io_err)?;
                }
            }
            sync_dir_best_effort(&self.plugins_root);
            Ok(())
        };
        let publication = (|| {
            #[cfg(test)]
            if FAIL_PUBLISHED_VERIFY.with(|flag| flag.replace(false)) { return Err(StageError::DigestMismatch); }
            if let Some(id) = candidate_id
                && (dir_id(&live_dir)? != id || inspect_package_dir(&live_dir)? != staged_identity)
            { return Err(StageError::DigestMismatch); }
            match &undo {
                Undo::RestoreLive(path) | Undo::SwapBackup(path) | Undo::SwapDisplaced(path) => {
                    verify_displaced(path, previous_id, self.preview.current.as_ref())?;
                }
                Undo::RemoveLive => {}
            }
            Ok(())
        })();
        if let Err(err) = publication {
            compensate()?;
            return Err(err);
        }

        let prev_record = state.plugins.get(&self.preview.plugin_name);
        let mut cleared_owner_epochs = prev_record
            .map(|r| r.cleared_owner_epochs.clone())
            .unwrap_or_default();

        let (grants_report, pending_grant_invalidation) = if self.preview.will_invalidate_grants {
            match owner.filter(|&id| id != 0) {
                Some(owner_id) => {
                    let report = invalidate_plugin_grants(owner_id, &self.preview.plugin_name, grant_store);
                    match report {
                        GrantInvalidation::Cleared { .. } | GrantInvalidation::NotRequired => {
                            record_owner_epoch(&mut cleared_owner_epochs, owner_id, grant_epoch);
                            (report, false)
                        }
                        GrantInvalidation::Incomplete { .. } | GrantInvalidation::DeferredNoOwner => (report, true),
                    }
                }
                None => (GrantInvalidation::DeferredNoOwner, true),
            }
        } else {
            (GrantInvalidation::NotRequired, false)
        };

        if self.preview.operation == Operation::Uninstall {
            state.plugins.remove(&self.preview.plugin_name);
        } else {
            let updated_record = PluginRecord {
                plugin_name: self.preview.plugin_name.clone(),
                dir_name: self.preview.dir_name.clone(),
                active: staged_identity.clone(),
                backup: created_backup.clone(),
                transition_count,
                grant_epoch,
                pending_grant_invalidation,
                cleared_owner_epochs,
                updated_unix_secs: now_unix_secs(),
            };
            state
                .plugins
                .insert(self.preview.plugin_name.clone(), updated_record);
        }

        if let Err(err) = save_state_locked(&locked.dir, &state) {
            compensate()?;
            return Err(err);
        }

        if let Some(displaced) = displaced_dir {
            let _ = fs::remove_dir_all(displaced);
        }
        if let Some(old_id) = superseded_backup_id {
            let keep_new = created_backup
                .as_ref()
                .is_some_and(|backup| backup.backup_id == old_id);
            if !keep_new {
                let old_backup = self.staging_root.join(BACKUPS_DIR).join(old_id);
                let _ = fs::remove_dir_all(old_backup);
            }
        }

        Ok((CommitOutcome {
            operation: self.preview.operation,
            plugin_name: self.preview.plugin_name.clone(),
            dir_name: self.preview.dir_name.clone(),
            active: staged_identity,
            backup: created_backup,
            grants: grants_report,
        }, DiskGeneration { transition: transition_count, grant_epoch }))
    }
}

#[derive(Clone)]
pub(super) struct PluginLifecycle {
    plugins_root: PathBuf,
    staging_root: PathBuf,
}

impl PluginLifecycle {
    pub(super) fn default_local() -> Option<Self> {
        let base = directories::BaseDirs::new()?;
        Some(Self::for_homebrew(&base.home_dir().join("homebrew")))
    }

    pub(super) fn for_homebrew(homebrew_root: &Path) -> Self {
        Self {
            plugins_root: homebrew_root.join("plugins"),
            staging_root: homebrew_root.join(".aurora-stage"),
        }
    }

    #[cfg(test)]
    pub(super) fn is_for_homebrew(&self, homebrew: &Path) -> bool {
        let expected = Self::for_homebrew(homebrew);
        self.plugins_root == expected.plugins_root && self.staging_root == expected.staging_root
    }

    pub(super) fn load_state(&self) -> Result<StagingState, StageError> {
        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let Some(locked) = open_locked_staging_dir(&self.staging_root, false, false)? else {
            return Ok(StagingState::empty());
        };
        load_state_locked(&locked.dir)
    }

    /// Reconcile and revoke any Always-Allow grants invalidated by earlier
    /// staged installs, upgrades, or rollbacks for `owner`. Returns
    /// `NotRequired` without creating any directories if no staging state
    /// exists yet.
    pub(super) fn reconcile_pending_grants(
        &self,
        owner: u64,
        grant_store: &impl GrantStore,
    ) -> Result<GrantInvalidation, StageError> {
        if owner == 0 {
            return Ok(GrantInvalidation::DeferredNoOwner);
        }
        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let Some(locked) = open_locked_staging_dir(&self.staging_root, false, true)? else {
            return Ok(GrantInvalidation::NotRequired);
        };
        let mut state = load_state_locked(&locked.dir)?;
        let tag = owner_tag(owner);
        let mut total_revoked = 0usize;
        let mut total_failed = 0usize;
        let mut ran_any = false;
        let mut dirty = false;

        for record in state.plugins.values_mut() {
            // Pending work for another owner does not invalidate this owner's confirmed epoch.
            let needs_owner_cleanup = record.cleared_owner_epochs.get(&tag).copied() != Some(record.grant_epoch);
            if !needs_owner_cleanup {
                continue;
            }
            ran_any = true;
            match invalidate_plugin_grants(owner, &record.plugin_name, grant_store) {
                GrantInvalidation::Cleared { revoked } => {
                    total_revoked = total_revoked.saturating_add(revoked);
                    record_owner_epoch(&mut record.cleared_owner_epochs, owner, record.grant_epoch);
                    record.pending_grant_invalidation = false;
                    dirty = true;
                }
                GrantInvalidation::NotRequired => {
                    record_owner_epoch(&mut record.cleared_owner_epochs, owner, record.grant_epoch);
                    record.pending_grant_invalidation = false;
                    dirty = true;
                }
                GrantInvalidation::Incomplete { revoked, failed } => {
                    total_revoked = total_revoked.saturating_add(revoked);
                    total_failed = total_failed.saturating_add(failed);
                    dirty |= !record.pending_grant_invalidation;
                    record.pending_grant_invalidation = true;
                }
                GrantInvalidation::DeferredNoOwner => {
                    total_failed = total_failed.saturating_add(1);
                }
            }
        }

        if dirty {
            save_state_locked(&locked.dir, &state)?;
        }

        if !ran_any {
            Ok(GrantInvalidation::NotRequired)
        } else if total_failed > 0 {
            Ok(GrantInvalidation::Incomplete {
                revoked: total_revoked,
                failed: total_failed,
            })
        } else {
            Ok(GrantInvalidation::Cleared {
                revoked: total_revoked,
            })
        }
    }

    pub(super) fn preview_install(
        &self,
        source_dir: &Path,
        dir_name: &str,
        expected_sha256: &str,
    ) -> Result<StagedPlan, StageError> {
        validate_target_dir_name(dir_name)?;
        if !valid_hex64(expected_sha256) {
            return Err(StageError::DigestMismatch);
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let live_dir = self.plugins_root.join(dir_name);
        match fs::symlink_metadata(&live_dir) {
            Ok(_) => return Err(StageError::AlreadyInstalled),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(io_err(err)),
        }

        let source_identity = inspect_package_dir(source_dir)?;
        if is_npu_locked(&source_identity.name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if source_identity.sha256 != expected_sha256 {
            return Err(StageError::DigestMismatch);
        }
        ensure_no_duplicate_name(&self.plugins_root, &source_identity.name, None)?;

        let generation = load_state_locked(&locked.dir)?.plugins.get(&source_identity.name).map(|r| r.transition_count);
        let live_id = None;
        let staged_dir = self.staging_root.join(WORK_DIR).join(unique_token("stage"));
        let verified = stage_verified_tree(source_dir, &staged_dir, &source_identity)?;

        let requests_root = verified.root;
        Ok(StagedPlan {
            generation,
            live_id,
            preview: StagePreview {
                operation: Operation::Install,
                plugin_name: verified.name.clone(),
                dir_name: dir_name.to_owned(),
                current: None,
                target: verified,
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root,
                root_escalated: requests_root,
            },
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
            staged_dir: Some(staged_dir),
            backup_id: None,
        })
    }

    pub(super) fn preview_upgrade(
        &self,
        source_dir: &Path,
        dir_name: &str,
        expected_sha256: &str,
    ) -> Result<StagedPlan, StageError> {
        validate_target_dir_name(dir_name)?;
        if !valid_hex64(expected_sha256) {
            return Err(StageError::DigestMismatch);
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let live_dir = self.plugins_root.join(dir_name);
        match fs::symlink_metadata(&live_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StageError::UnsafeFileType("live plugin directory"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
            Err(err) => return Err(io_err(err)),
        }

        check_live_not_npu_locked(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;

        let source_identity = inspect_package_dir(source_dir)?;
        if is_npu_locked(&source_identity.name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if source_identity.name != live_identity.name {
            return Err(StageError::PluginIdentityMismatch);
        }
        if source_identity.sha256 != expected_sha256 {
            return Err(StageError::DigestMismatch);
        }
        if source_identity.version == live_identity.version
            && source_identity.sha256 == live_identity.sha256
        {
            return Err(StageError::NoChange);
        }
        ensure_no_duplicate_name(&self.plugins_root, &source_identity.name, Some(dir_name))?;

        let generation = load_state_locked(&locked.dir)?.plugins.get(&source_identity.name).map(|r| r.transition_count);
        let live_id = Some(dir_id(&live_dir)?);
        let staged_dir = self.staging_root.join(WORK_DIR).join(unique_token("stage"));
        let verified = stage_verified_tree(source_dir, &staged_dir, &source_identity)?;

        let requests_root = verified.root;
        let root_escalated = requests_root && !live_identity.root;
        Ok(StagedPlan {
            generation,
            live_id,
            preview: StagePreview {
                operation: Operation::Upgrade,
                plugin_name: verified.name.clone(),
                dir_name: dir_name.to_owned(),
                current: Some(live_identity),
                target: verified,
                will_create_backup: true,
                will_invalidate_grants: true,
                requests_root,
                root_escalated,
            },
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
            staged_dir: Some(staged_dir),
            backup_id: None,
        })
    }

    /// Verify the catalog's stage generation still owns the exact local package.
    /// This readback does not grant permissions or check Loader health.
    pub(super) fn verify_active_record(&self, expected: &PluginRecord) -> Result<(), StageError> {
        if !valid_dir_name(&expected.dir_name) {
            return Err(StageError::PreconditionChanged);
        }
        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, false, false)?
            .ok_or(StageError::PreconditionChanged)?;
        let state = load_state_locked(&locked.dir)?;
        if state.plugins.get(&expected.plugin_name) != Some(expected) {
            return Err(StageError::PreconditionChanged);
        }
        self.verify_active_package(&expected.dir_name, &expected.active)
    }

    /// Read back the same transaction's code and generation; no writes or Loader calls.
    #[cfg(test)]
    pub(super) fn verify_published_reload(
        &self, expected: &CommitOutcome, generation: DiskGeneration,
    ) -> Result<(), StageError> {
        if !matches!(expected.operation, Operation::Upgrade | Operation::Rollback)
            || !valid_dir_name(&expected.dir_name)
        {
            return Err(StageError::PreconditionChanged);
        }
        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, false, false)?
            .ok_or(StageError::PreconditionChanged)?;
        let state = load_state_locked(&locked.dir)?;
        if !generation.matches_published(&state, expected) {
            return Err(StageError::PreconditionChanged);
        }
        self.verify_active_package(&expected.dir_name, &expected.active)
    }

    fn verify_active_package(&self, dir_name: &str, expected: &PackageIdentity) -> Result<(), StageError> {
        verify_plugins_root(&self.plugins_root)?;
        let live = inspect_package_dir(&self.plugins_root.join(dir_name))?;
        if &live != expected {
            return Err(StageError::DigestMismatch);
        }
        Ok(())
    }

    /// Disk-only rollback. Check the original backup and repeat both generation
    /// checks under the same lock as the actual restore. Not a Loader write permit.
    #[cfg(test)]
    pub(super) fn restore_failed_disk_for_test(
        &self, failed: &CommitOutcome, generation: DiskGeneration, owner: Option<u64>,
        grant_store: &impl GrantStore,
    ) -> Result<DiskRecovery, StageError> {
        self.restore_failed_disk_with_store(failed, generation, owner, grant_store)
    }

    #[cfg(test)]
    fn restore_failed_disk_with_store(
        &self, failed: &CommitOutcome, generation: DiskGeneration, owner: Option<u64>,
        grant_store: &impl GrantStore,
    ) -> Result<DiskRecovery, StageError> {
        let plan = self.preview_failed_upgrade(failed)?;
        let (rollback, _) = plan.commit_bound(owner, grant_store, Some(generation))?;
        Ok(rollback.disk_recovery(failed))
    }

    /// Compensation is authorized by the original upgrade, never by a plugin name
    /// alone. A concurrent upgrade (even to identical bytes) has a new backup ID.
    #[cfg(test)]
    pub(super) fn preview_failed_upgrade(&self, failed: &CommitOutcome) -> Result<StagedPlan, StageError> {
        if failed.operation != Operation::Upgrade {
            return Err(StageError::PreconditionChanged);
        }
        let backup = failed.backup.as_ref().ok_or(StageError::NoRollbackBackup)?;
        if failed.active.name != failed.plugin_name || backup.identity.name != failed.plugin_name
            || backup.dir_name != failed.dir_name || !valid_dir_name(&failed.dir_name) {
            return Err(StageError::PreconditionChanged);
        }
        let plan = self.preview_rollback(&failed.plugin_name)?;
        if plan.backup_id.as_deref() != Some(backup.backup_id.as_str())
            || plan.preview.dir_name != failed.dir_name
            || plan.preview.current.as_ref() != Some(&failed.active)
            || plan.preview.target != backup.identity
        {
            return Err(StageError::PreconditionChanged);
        }
        // commit_with_grants repeats identity and generation checks under the lock.
        Ok(plan)
    }

    pub(super) fn preview_rollback(&self, plugin_name: &str) -> Result<StagedPlan, StageError> {
        if is_npu_locked(plugin_name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if !displayable(plugin_name) {
            return Err(StageError::CorruptManifest("invalid plugin name"));
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, false, true)?
            .ok_or(StageError::NoRollbackBackup)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let state = load_state_locked(&locked.dir)?;
        let record = state
            .plugins
            .get(plugin_name)
            .ok_or(StageError::NoRollbackBackup)?;
        let backup = record.backup.as_ref().ok_or(StageError::NoRollbackBackup)?;
        validate_target_dir_name(&record.dir_name)?;
        if backup.dir_name != record.dir_name
            || backup.identity.name != plugin_name
            || is_npu_locked(&backup.identity.name)
            || is_npu_locked(&backup.dir_name)
        {
            return Err(StageError::StateCorrupt);
        }

        let live_dir = self.plugins_root.join(&record.dir_name);
        match fs::symlink_metadata(&live_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StageError::UnsafeFileType("live plugin directory"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
            Err(err) => return Err(io_err(err)),
        }
        check_live_not_npu_locked(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;
        if live_identity.name != plugin_name {
            return Err(StageError::PluginIdentityMismatch);
        }

        if live_identity != record.active { return Err(StageError::PreconditionChanged); }
        ensure_no_duplicate_name(
            &self.plugins_root,
            &live_identity.name,
            Some(&record.dir_name),
        )?;
        let live_id = Some(dir_id(&live_dir)?);
        let backup_dir = self.staging_root.join(BACKUPS_DIR).join(&backup.backup_id);
        match fs::symlink_metadata(&backup_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StageError::UnsafeFileType("rollback backup directory"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::BackupMissing),
            Err(err) => return Err(io_err(err)),
        }
        let backup_identity = inspect_package_dir(&backup_dir)?;
        if backup_identity != backup.identity {
            return Err(StageError::DigestMismatch);
        }
        if is_npu_locked(&backup_identity.name) {
            return Err(StageError::ReadOnlyLocked);
        }

        let staged_dir = self.staging_root.join(WORK_DIR).join(unique_token("rollback"));
        let verified = stage_verified_tree(&backup_dir, &staged_dir, &backup.identity)?;

        let requests_root = verified.root;
        let root_escalated = requests_root && !live_identity.root;
        Ok(StagedPlan {
            generation: Some(record.transition_count),
            live_id,
            preview: StagePreview {
                operation: Operation::Rollback,
                plugin_name: verified.name.clone(),
                dir_name: record.dir_name.clone(),
                current: Some(live_identity),
                target: verified,
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root,
                root_escalated,
            },
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
            staged_dir: Some(staged_dir),
            backup_id: Some(backup.backup_id.clone()),
        })
    }

    pub(super) fn find_plugin_dir(&self, plugin_name: &str) -> Result<String, StageError> {
        if is_npu_locked(plugin_name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if !displayable(plugin_name) {
            return Err(StageError::CorruptManifest("invalid plugin name"));
        }
        verify_plugins_root(&self.plugins_root)?;
        find_live_plugin_dir(&self.plugins_root, plugin_name)
    }

    pub(super) fn preview_uninstall(&self, plugin_name: &str) -> Result<StagedPlan, StageError> {
        if is_npu_locked(plugin_name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if !displayable(plugin_name) {
            return Err(StageError::CorruptManifest("invalid plugin name"));
        }

        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        ensure_private_subdir(&self.staging_root, BACKUPS_DIR)?;
        verify_plugins_root(&self.plugins_root)?;

        let state = load_state_locked(&locked.dir)?;
        let dir_name = if let Some(record) = state.plugins.get(plugin_name) {
            validate_target_dir_name(&record.dir_name)?;
            let candidate = self.plugins_root.join(&record.dir_name);
            if fs::symlink_metadata(&candidate).is_ok() {
                record.dir_name.clone()
            } else {
                find_live_plugin_dir(&self.plugins_root, plugin_name)?
            }
        } else {
            find_live_plugin_dir(&self.plugins_root, plugin_name)?
        };
        validate_target_dir_name(&dir_name)?;

        let live_dir = self.plugins_root.join(&dir_name);
        match fs::symlink_metadata(&live_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StageError::UnsafeFileType("live plugin directory"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(StageError::NotInstalled),
            Err(err) => return Err(io_err(err)),
        }
        check_live_not_npu_locked(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;
        if is_npu_locked(&live_identity.name) {
            return Err(StageError::ReadOnlyLocked);
        }
        if live_identity.name != plugin_name {
            return Err(StageError::PluginIdentityMismatch);
        }
        ensure_no_duplicate_name(&self.plugins_root, &live_identity.name, Some(&dir_name))?;

        let requests_root = live_identity.root;
        Ok(StagedPlan {
            generation: state.plugins.get(plugin_name).map(|r| r.transition_count),
            live_id: Some(dir_id(&live_dir)?),
            preview: StagePreview {
                operation: Operation::Uninstall,
                plugin_name: live_identity.name.clone(),
                dir_name,
                current: Some(live_identity.clone()),
                target: live_identity,
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root,
                root_escalated: false,
            },
            plugins_root: self.plugins_root.clone(),
            staging_root: self.staging_root.clone(),
            staged_dir: None,
            backup_id: None,
        })
    }

    pub(super) fn preview_install_zip(&self, zip_path: &Path) -> Result<StagedPlan, StageError> {
        let extracted = self.extract_zip_to_staging_work(zip_path)?;
        let digest = compute_package_digest(&extracted.package_root)?;
        self.preview_install(&extracted.package_root, &extracted.dir_name, &digest)
    }

    pub(super) fn preview_upgrade_zip(
        &self,
        zip_path: &Path,
        target_dir_name: &str,
    ) -> Result<StagedPlan, StageError> {
        validate_target_dir_name(target_dir_name)?;
        let extracted = self.extract_zip_to_staging_work(zip_path)?;
        let digest = compute_package_digest(&extracted.package_root)?;
        self.preview_upgrade(&extracted.package_root, target_dir_name, &digest)
    }

    pub(super) fn allocate_download_zip_path(&self) -> Result<PathBuf, StageError> {
        let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
        let _locked = open_locked_staging_dir(&self.staging_root, true, true)?
            .ok_or(StageError::PreconditionChanged)?;
        ensure_private_subdir(&self.staging_root, WORK_DIR)?;
        Ok(self
            .staging_root
            .join(WORK_DIR)
            .join(format!("{}.zip", unique_token("dl"))))
    }

    fn extract_zip_to_staging_work(&self, zip_path: &Path) -> Result<ExtractedPackage, StageError> {
        let norm = zip_path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if norm.contains("/run/vela-npu/power") {
            return Err(StageError::ReadOnlyLocked);
        }
        // Rust pre-check: non-symlink regular file, nlink == 1, size <= MAX_ZIP_BYTES.
        let _zip_file = open_regular_readonly(zip_path, MAX_ZIP_BYTES)?;

        let work_dir = {
            let _guard = STAGE_LOCK.lock().map_err(|_| StageError::PreconditionChanged)?;
            let _locked = open_locked_staging_dir(&self.staging_root, true, true)?
                .ok_or(StageError::PreconditionChanged)?;
            ensure_private_subdir(&self.staging_root, WORK_DIR)?;
            let dir = self.staging_root.join(WORK_DIR).join(unique_token("zip"));
            DirBuilder::new().mode(0o700).create(&dir).map_err(io_err)?;
            dir
        };

        let guard = WorkDirGuard(Some(work_dir.clone()));
        extract_zip_with_python(zip_path, &work_dir)?;
        let (package_root, raw_dir_name) = locate_extracted_package_root(&work_dir, zip_path)?;
        let identity = inspect_package_dir(&package_root)?;
        if is_npu_locked(&identity.name) {
            return Err(StageError::ReadOnlyLocked);
        }
        let dir_name = if valid_dir_name(&raw_dir_name) && !is_npu_locked(&raw_dir_name) {
            raw_dir_name
        } else {
            let sanitized = sanitize_dir_name(&identity.name);
            validate_target_dir_name(&sanitized)?;
            sanitized
        };
        validate_target_dir_name(&dir_name)?;

        Ok(ExtractedPackage {
            _work: guard,
            package_root,
            dir_name,
        })
    }
}

struct WorkDirGuard(Option<PathBuf>);

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

struct ExtractedPackage {
    _work: WorkDirGuard,
    package_root: PathBuf,
    dir_name: String,
}

const SAFE_ZIP_EXTRACT_PY: &str = r#"
import os, stat, sys, zipfile, zlib

zip_path, out_dir = sys.argv[1], sys.argv[2]
max_files = int(sys.argv[3])
max_dirs = int(sys.argv[4])
max_file_bytes = int(sys.argv[5])
max_total_bytes = int(sys.argv[6])
max_depth = int(sys.argv[7])

root_real = os.path.realpath(out_dir)

def check_path(raw):
    if "\x00" in raw or "\\" in raw or raw.startswith("/") or ":" in raw:
        sys.exit(10)
    trimmed = raw.rstrip("/")
    if not trimmed:
        sys.exit(10)
    parts = trimmed.split("/")
    if len(parts) > max_depth + 1:
        sys.exit(12)
    for part in parts:
        if part in ("", ".", ".."):
            sys.exit(10)
    target = os.path.realpath(os.path.join(root_real, *parts))
    if not target.startswith(root_real + os.sep):
        sys.exit(10)
    cur = root_real
    for part in parts[:-1]:
        cur = os.path.join(cur, part)
        if os.path.islink(cur):
            sys.exit(11)
    return parts, target

try:
    with zipfile.ZipFile(zip_path, "r") as zf:
        infos = zf.infolist()
        if not infos:
            sys.exit(13)
        if len(infos) > max_files + max_dirs + 64:
            sys.exit(12)
        file_count = 0
        dir_count = 0
        total_bytes = 0
        created_dirs = set()
        for info in infos:
            unix_mode = (info.external_attr >> 16) & 0xFFFF
            file_type = stat.S_IFMT(unix_mode)
            if file_type == stat.S_IFLNK:
                sys.exit(11)
            if file_type != 0 and file_type not in (stat.S_IFREG, stat.S_IFDIR):
                sys.exit(11)
            parts, target = check_path(info.filename)
            if info.is_dir():
                if target not in created_dirs:
                    dir_count += 1
                    if dir_count > max_dirs:
                        sys.exit(12)
                    os.makedirs(target, mode=0o755, exist_ok=True)
                    created_dirs.add(target)
                continue
            file_count += 1
            if file_count > max_files:
                sys.exit(12)
            if info.file_size > max_file_bytes:
                sys.exit(12)
            parent = os.path.dirname(target)
            if parent != root_real and parent not in created_dirs:
                dir_count += 1
                if dir_count > max_dirs:
                    sys.exit(12)
                os.makedirs(parent, mode=0o755, exist_ok=True)
                created_dirs.add(parent)
            mode = 0o755 if (unix_mode & 0o111) else 0o644
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
            fd = os.open(target, flags, mode)
            written = 0
            try:
                try:
                    dst = os.fdopen(fd, "wb")
                except Exception:
                    os.close(fd)
                    raise
                with dst, zf.open(info, "r") as src:
                    while True:
                        chunk = src.read(16384)
                        if not chunk:
                            break
                        written += len(chunk)
                        total_bytes += len(chunk)
                        if written > max_file_bytes or total_bytes > max_total_bytes:
                            sys.exit(12)
                        dst.write(chunk)
                    dst.flush()
                    os.fchmod(dst.fileno(), mode)
            except SystemExit:
                raise
            except Exception:
                sys.exit(13)
except SystemExit:
    raise
except (zipfile.BadZipFile, zipfile.LargeZipFile, zlib.error, EOFError):
    sys.exit(13)
except OSError:
    sys.exit(13)
"#;

fn extract_zip_with_python(zip_path: &Path, extract_dir: &Path) -> Result<(), StageError> {
    let status = std::process::Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(SAFE_ZIP_EXTRACT_PY)
        .arg(zip_path)
        .arg(extract_dir)
        .arg(MAX_STAGE_FILES.to_string())
        .arg(MAX_STAGE_DIRS.to_string())
        .arg(MAX_STAGE_FILE_BYTES.to_string())
        .arg(MAX_STAGE_TOTAL_BYTES.to_string())
        .arg(MAX_STAGE_DEPTH.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(io_err)?;
    match status.code() {
        Some(0) => Ok(()),
        Some(10) => Err(StageError::UnsafeFileType("zip path traversal")),
        Some(11) => Err(StageError::UnsafeFileType("symlink or special file in zip")),
        Some(12) => Err(StageError::LimitExceeded("zip extraction limit")),
        Some(13) => Err(StageError::CorruptManifest("invalid zip archive")),
        _ => Err(StageError::CorruptManifest("zip extraction failed")),
    }
}

fn locate_extracted_package_root(
    extract_dir: &Path,
    zip_path: &Path,
) -> Result<(PathBuf, String), StageError> {
    if fs::symlink_metadata(extract_dir.join("plugin.json"))
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
    {
        let stem = zip_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin")
            .to_owned();
        return Ok((extract_dir.to_path_buf(), stem));
    }
    let mut top_dirs = Vec::new();
    for item in fs::read_dir(extract_dir).map_err(io_err)? {
        let item = item.map_err(io_err)?;
        let name = item.file_name();
        if name.as_bytes() == b"__MACOSX" || name.as_bytes().starts_with(b".") {
            continue;
        }
        let ft = item.file_type().map_err(io_err)?;
        if ft.is_symlink() {
            return Err(StageError::UnsafeFileType("symlink in zip root"));
        }
        if ft.is_dir() {
            top_dirs.push((item.path(), name.to_string_lossy().into_owned()));
        }
    }
    if top_dirs.len() == 1 {
        let (dir, name) = top_dirs.pop().unwrap();
        if fs::symlink_metadata(dir.join("plugin.json"))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            return Ok((dir, name));
        }
    }
    Err(StageError::CorruptManifest("missing plugin.json in zip archive"))
}

fn sanitize_dir_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(64));
    for ch in name.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', '.', '_']).to_owned();
    if trimmed.is_empty() {
        "decky-plugin".to_owned()
    } else {
        trimmed
    }
}

fn find_live_plugin_dir(plugins_root: &Path, plugin_name: &str) -> Result<String, StageError> {
    let mut count = 0usize;
    let mut found: Option<String> = None;
    for item in fs::read_dir(plugins_root).map_err(io_err)? {
        count += 1;
        if count > MAX_PLUGINS * 4 {
            return Err(StageError::LimitExceeded("plugins directory entries"));
        }
        let item = item.map_err(io_err)?;
        let leaf = item.file_name();
        if leaf.as_bytes().starts_with(b".") {
            continue;
        }
        let ft = item.file_type().map_err(io_err)?;
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let manifest_path = item.path().join("plugin.json");
        if let Ok(bytes) = read_regular_bounded(&manifest_path, MAX_METADATA)
            && let Ok(raw) = serde_json::from_slice::<RawNameOnly>(&bytes)
            && raw.name == plugin_name
        {
            let dir_str = leaf
                .to_str()
                .ok_or(StageError::InvalidDirName)?
                .to_owned();
            if found.is_some() {
                return Err(StageError::DuplicatePluginName);
            }
            found = Some(dir_str);
        }
    }
    found.ok_or(StageError::NotInstalled)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StorePluginEntry {
    pub name: String,
    pub author: String,
    pub description: String,
    pub tags: Vec<String>,
    pub version: String,
    pub download_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoreUpdateCandidate {
    pub plugin_name: String,
    pub installed_version: String,
    pub available: StorePluginEntry,
}

const MAX_REDIRECT_HOPS: usize = 5;

fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_public_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_public_ipv4(v4);
            }
            let segs = v6.segments();
            !((segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xffc0) == 0xfec0
                || (segs[0] == 0x2001 && segs[1] == 0x0db8)
                || segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
                || segs[..3] == [0x0064, 0xff9b, 0x0001]
                || segs[..6] == [0, 0, 0, 0, 0xffff, 0]
                || segs[..4] == [0x0100, 0, 0, 0]
                || (segs[0] == 0x2001 && segs[1] == 0)
                || segs[..3] == [0x2001, 0x0002, 0]
                || segs[0] == 0x2002)
        }
    }
}

fn validate_resolved_addrs(addrs: &[SocketAddr]) -> Result<Vec<SocketAddr>, StageError> {
    if addrs.is_empty() {
        return Err(StageError::UnsafeFileType("dns resolution returned no addresses"));
    }
    if addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(StageError::UnsafeFileType("private or loopback download host"));
    }
    Ok(addrs.to_vec())
}

struct PublicOnlyDnsResolver;

impl reqwest::dns::Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            let valid = validate_resolved_addrs(&resolved).map_err(|err| {
                let reason = match err {
                    StageError::UnsafeFileType(msg) => msg,
                    _ => "blocked non-public dns resolution",
                };
                Box::new(io::Error::new(ErrorKind::PermissionDenied, reason))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            let addrs: reqwest::dns::Addrs = Box::new(valid.into_iter());
            Ok(addrs)
        })
    }
}

fn is_obfuscated_ipv4_host(raw_host: &str) -> bool {
    let host = raw_host.trim_end_matches('.');
    if host.is_empty() || host.starts_with('[') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let all_numeric = !labels.is_empty()
        && labels.iter().all(|label| {
            if label.is_empty() {
                return false;
            }
            if let Some(hex) = label.strip_prefix("0x").or_else(|| label.strip_prefix("0X")) {
                !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
            } else {
                label.bytes().all(|b| b.is_ascii_digit())
            }
        });
    if !all_numeric {
        return false;
    }
    let is_canonical_ipv4 = labels.len() == 4
        && labels.iter().all(|label| {
            !label.starts_with("0x")
                && !label.starts_with("0X")
                && (label.len() == 1 || !label.starts_with('0'))
        });
    !is_canonical_ipv4
}

fn validate_https_public_parsed_url(url: &reqwest::Url) -> Result<(), StageError> {
    let raw = url.as_str();
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
        return Err(StageError::CorruptManifest("invalid download url"));
    }
    if raw.to_ascii_lowercase().contains("/run/vela-npu/power") {
        return Err(StageError::ReadOnlyLocked);
    }
    if url.scheme() != "https" {
        return Err(StageError::CorruptManifest("only https urls are allowed"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(StageError::CorruptManifest("credentials in url are forbidden"));
    }
    let Some(host_str) = url.host_str() else {
        return Err(StageError::CorruptManifest("invalid download url"));
    };
    let clean = host_str.trim_end_matches('.');
    let unbracketed = clean
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(clean);
    if unbracketed.is_empty() {
        return Err(StageError::UnsafeFileType("private or loopback download host"));
    }
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err(StageError::UnsafeFileType("private or loopback download host"));
        }
        return Ok(());
    }
    if is_obfuscated_ipv4_host(unbracketed) {
        return Err(StageError::UnsafeFileType("private or loopback download host"));
    }
    let lower = unbracketed.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || !lower.contains('.')
    {
        return Err(StageError::UnsafeFileType("private or loopback download host"));
    }
    Ok(())
}

fn validate_https_public_url(raw: &str) -> Result<reqwest::Url, StageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err(StageError::CorruptManifest("invalid download url"));
    }
    if trimmed.to_ascii_lowercase().contains("/run/vela-npu/power") {
        return Err(StageError::ReadOnlyLocked);
    }
    if let Some((_, after_scheme)) = trimmed.split_once("://") {
        let raw_authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if raw_authority.contains('@') {
            return Err(StageError::CorruptManifest("credentials in url are forbidden"));
        }
        let raw_host = if raw_authority.starts_with('[') {
            raw_authority
        } else {
            raw_authority.split(':').next().unwrap_or("")
        };
        if is_obfuscated_ipv4_host(raw_host) {
            return Err(StageError::UnsafeFileType("private or loopback download host"));
        }
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| StageError::CorruptManifest("invalid download url"))?;
    validate_https_public_parsed_url(&parsed)?;
    Ok(parsed)
}

fn validate_redirect_hop(previous_hops: usize, next_url: &reqwest::Url) -> Result<(), &'static str> {
    if previous_hops >= MAX_REDIRECT_HOPS {
        return Err("too many redirects");
    }
    validate_https_public_parsed_url(next_url).map_err(|err| match err {
        StageError::ReadOnlyLocked => "forbidden npu redirect target",
        StageError::UnsafeFileType(_) => "blocked non-public redirect host",
        _ => "invalid redirect target url",
    })
}

fn public_https_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        match validate_redirect_hop(attempt.previous().len(), attempt.url()) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    })
}

/// Validate a remote Decky Store / direct HTTPS `.zip` URL fail-closed.
pub(super) fn validate_store_zip_url(raw: &str) -> Result<(), StageError> {
    let parsed = validate_https_public_url(raw)?;
    if parsed.path().is_empty() || parsed.path() == "/" {
        return Err(StageError::CorruptManifest("missing url path"));
    }
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let path_only = parsed.path().to_ascii_lowercase();
    let allowed_host = host == "plugins.deckbrew.xyz"
        || host.ends_with(".deckbrew.xyz")
        || host == "cdn.tzatzikiweeb.moe"
        || host == "github.com"
        || host.ends_with(".githubusercontent.com");
    if !allowed_host && !path_only.ends_with(".zip") {
        return Err(StageError::CorruptManifest("download url must be a .zip package"));
    }
    Ok(())
}

const STORE_DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
const STORE_CATALOG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Bounded HTTPS `.zip` downloader reusing workspace `reqwest`.
pub(super) async fn download_zip_bounded(url: &str, dest_path: &Path) -> Result<u64, StageError> {
    validate_store_zip_url(url)?;
    let client = reqwest::Client::builder()
        .dns_resolver(Arc::new(PublicOnlyDnsResolver))
        .redirect(public_https_redirect_policy())
        .timeout(STORE_DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|e| StageError::Io(e.to_string()))?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| StageError::Io(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(StageError::Io(format!("http status {}", resp.status())));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_ZIP_BYTES
    {
        return Err(StageError::LimitExceeded("remote zip size"));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(dest_path)
        .map_err(io_err)?;
    let mut total = 0u64;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| StageError::Io(e.to_string()))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_ZIP_BYTES {
            drop(file);
            let _ = fs::remove_file(dest_path);
            return Err(StageError::LimitExceeded("remote zip size"));
        }
        if let Err(err) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(dest_path);
            return Err(io_err(err));
        }
    }
    file.sync_all().map_err(io_err)?;
    Ok(total)
}

#[derive(Deserialize)]
struct RawStoreVersion {
    name: String,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    artifact: Option<String>,
}

#[derive(Deserialize)]
struct RawStorePlugin {
    name: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    versions: Vec<RawStoreVersion>,
}

/// Fetch bounded Decky Store plugin catalog (`plugins.deckbrew.xyz`),
/// unconditionally excluding any NPU-locked plugin entry.
pub(super) async fn fetch_decky_store_catalog() -> Result<Vec<StorePluginEntry>, StageError> {
    let client = reqwest::Client::builder()
        .dns_resolver(Arc::new(PublicOnlyDnsResolver))
        .redirect(public_https_redirect_policy())
        .timeout(STORE_CATALOG_TIMEOUT)
        .build()
        .map_err(|e| StageError::Io(e.to_string()))?;
    let mut resp = client
        .get(DECKY_STORE_PLUGINS_URL)
        .send()
        .await
        .map_err(|e| StageError::Io(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(StageError::Io(format!("http status {}", resp.status())));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| StageError::Io(e.to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_STORE_CATALOG_BYTES {
            return Err(StageError::LimitExceeded("store catalog size"));
        }
        body.extend_from_slice(&chunk);
    }
    parse_store_catalog_json(&body)
}

pub(super) fn parse_store_catalog_json(bytes: &[u8]) -> Result<Vec<StorePluginEntry>, StageError> {
    if bytes.len() > MAX_STORE_CATALOG_BYTES {
        return Err(StageError::LimitExceeded("store catalog size"));
    }
    let raw: Vec<RawStorePlugin> = serde_json::from_slice(bytes)
        .map_err(|_| StageError::CorruptManifest("invalid store catalog json"))?;
    let mut out = Vec::new();
    // Retain every validated entry from this bounded complete response. A
    // later window or a search must see its tail; all admission checks below
    // still apply to every item, including the former first omitted item.
    for plugin in raw {
        if !displayable(&plugin.name) || is_npu_locked(&plugin.name) {
            continue;
        }
        let Some(latest) = plugin.versions.first() else {
            continue;
        };
        if !displayable(&latest.name) {
            continue;
        }
        let download_url = if let Some(artifact) = latest
            .artifact
            .as_deref()
            .filter(|u| validate_store_zip_url(u).is_ok())
        {
            artifact.to_owned()
        } else if let Some(hash) = latest
            .hash
            .as_deref()
            .filter(|h| !h.is_empty() && h.len() <= 128 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            format!("{DECKY_STORE_CDN_PREFIX}{hash}.zip")
        } else {
            continue;
        };
        if validate_store_zip_url(&download_url).is_err() {
            continue;
        }
        let author = plugin
            .author
            .filter(|a| displayable(a))
            .unwrap_or_else(|| "Unknown".to_owned());
        let description = plugin
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty() && displayable(d))
            .map(|d| d.chars().take(160).collect::<String>())
            .unwrap_or_default();
        let tags = plugin
            .tags
            .into_iter()
            .filter(|tag| !tag.trim().is_empty() && displayable(tag))
            .take(8)
            .collect();
        out.push(StorePluginEntry {
            name: plugin.name,
            author,
            description,
            tags,
            version: latest.name.clone(),
            download_url,
        });
    }
    Ok(out)
}

// Accept the Store's existing optional v prefix and abbreviated numeric
// cores, but never order opaque/malformed labels just because they differ.
fn parse_store_version(raw: &str) -> Option<((u64, u64, u64), Option<&str>)> {
    fn identifiers_valid(value: &str, prerelease: bool) -> bool {
        value.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !(prerelease && part.len() > 1 && part.starts_with('0')
                    && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
    }

    let raw = raw.trim();
    let clean = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    let (version, build) = clean.split_once('+').map_or((clean, None), |(a, b)| (a, Some(b)));
    if build.is_some_and(|value| !identifiers_valid(value, false)) {
        return None;
    }
    let (core, pre) = version.split_once('-').map_or((version, None), |(a, b)| (a, Some(b)));
    if pre.is_some_and(|value| !identifiers_valid(value, true)) {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

fn compare_store_prerelease(a: Option<&str>, b: Option<&str>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            for (left, right) in a.split('.').zip(b.split('.')) {
                let order = match (
                    left.bytes().all(|byte| byte.is_ascii_digit()),
                    right.bytes().all(|byte| byte.is_ascii_digit()),
                ) {
                    (true, true) => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => left.cmp(right),
                };
                if !order.is_eq() {
                    return order;
                }
            }
            a.split('.').count().cmp(&b.split('.').count())
        }
    }
}

fn is_newer_store_version(installed: &str, latest: &str) -> bool {
    let (Some((base, base_pre)), Some((next, next_pre))) =
        (parse_store_version(installed), parse_store_version(latest))
    else {
        return false;
    };
    next.cmp(&base).then_with(|| compare_store_prerelease(next_pre, base_pre)).is_gt()
}


/// Compare installed plugins `(name, version)` against the Decky Store catalog,
/// returning actionable update candidates while unconditionally excluding
/// `Odin3 NPU Power 0.1.1` and any NPU-locked identifier.
pub(super) fn compute_available_updates(
    installed: &[(String, String)],
    catalog: &[StorePluginEntry],
) -> Vec<StoreUpdateCandidate> {
    let mut updates = Vec::new();
    for (name, installed_version) in installed {
        if is_npu_locked(name) {
            continue;
        }
        let Some(store_entry) = catalog.iter().find(|entry| {
            !is_npu_locked(&entry.name) && entry.name.eq_ignore_ascii_case(name)
        }) else {
            continue;
        };
        if is_newer_store_version(installed_version, &store_entry.version) {
            updates.push(StoreUpdateCandidate {
                plugin_name: name.clone(),
                installed_version: installed_version.clone(),
                available: store_entry.clone(),
            });
        }
    }
    updates
}

/// Compute the deterministic canonical SHA-256 digest for a validated plugin
/// package directory.
pub(super) fn compute_package_digest(package_dir: &Path) -> Result<String, StageError> {
    Ok(inspect_package_dir(package_dir)?.sha256)
}

fn invalidate_plugin_grants(
    owner: u64,
    plugin_name: &str,
    grant_store: &impl GrantStore,
) -> GrantInvalidation {
    let Some(entries) = grant_store.list(owner) else {
        return GrantInvalidation::Incomplete {
            revoked: 0,
            failed: 1,
        };
    };
    let had_matching = entries.iter().any(|entry| entry.name == plugin_name);
    let mut revoked = 0usize;
    let mut failed = 0usize;
    for entry in entries {
        if entry.name != plugin_name {
            continue;
        }
        match grant_store.revoke_outcome(owner, &entry.id) {
            grants::RevokeOutcome::Removed => revoked = revoked.saturating_add(1),
            grants::RevokeOutcome::NotFound => {}
            grants::RevokeOutcome::Failed => failed = failed.saturating_add(1),
        }
    }
    // A removal acknowledgment alone does not establish that the owner's scoped grants are gone.
    if had_matching && failed == 0 {
        failed = match grant_store.list(owner) {
            Some(current) => current.iter().filter(|entry| entry.name == plugin_name).count(),
            None => 1,
        };
    }
    if failed > 0 {
        GrantInvalidation::Incomplete { revoked, failed }
    } else {
        GrantInvalidation::Cleared { revoked }
    }
}

fn record_owner_epoch(map: &mut BTreeMap<String, u64>, owner: u64, epoch: u64) {
    let tag = owner_tag(owner);
    if !map.contains_key(&tag) && map.len() >= MAX_CLEARED_OWNERS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|&(_, &ep)| ep)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(tag, epoch);
}

#[derive(Deserialize)]
struct RawManifest {
    name: String,
    api_version: Option<u32>,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    author: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawPackage {
    version: String,
}

#[derive(Deserialize)]
struct RawNameOnly {
    name: String,
}

fn check_live_not_npu_locked(live_dir: &Path) -> Result<(), StageError> {
    let bytes = read_regular_bounded(&live_dir.join("plugin.json"), MAX_METADATA)?;
    let raw: RawNameOnly = serde_json::from_slice(&bytes)
        .map_err(|_| StageError::CorruptManifest("unidentified live plugin"))?;
    if !displayable(&raw.name) {
        return Err(StageError::CorruptManifest("unidentified live plugin"));
    }
    if is_npu_locked(&raw.name) {
        return Err(StageError::ReadOnlyLocked);
    }
    Ok(())
}

fn inspect_package_dir(dir: &Path) -> Result<PackageIdentity, StageError> {
    let root_meta = fs::symlink_metadata(dir).map_err(io_err)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(StageError::UnsafeFileType("package directory"));
    }

    let manifest_bytes = read_regular_bounded(&dir.join("plugin.json"), MAX_METADATA)
        .map_err(|err| match err {
            StageError::UnsafeFileType(_) | StageError::LimitExceeded(_) => err,
            _ => StageError::CorruptManifest("missing or unreadable plugin.json"),
        })?;
    let manifest: RawManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| StageError::CorruptManifest("invalid plugin.json"))?;
    if is_npu_locked(&manifest.name) {
        return Err(StageError::ReadOnlyLocked);
    }
    if !displayable(&manifest.name) {
        return Err(StageError::CorruptManifest("invalid plugin name"));
    }
    let Some(api_version @ (0 | 1 | 2 | 3)) = manifest.api_version else {
        return Err(StageError::CorruptManifest("unsupported or missing api_version"));
    };
    if manifest.flags.len() > MAX_FLAGS || manifest.flags.iter().any(|f| !displayable(f)) {
        return Err(StageError::CorruptManifest("invalid plugin flags"));
    }
    let root = manifest.flags.iter().any(|f| f == "root");
    let author = match manifest.author {
        Some(serde_json::Value::String(s)) if displayable(&s) => Some(s),
        _ => None,
    };

    let package_bytes = read_regular_bounded(&dir.join("package.json"), MAX_METADATA)
        .map_err(|err| match err {
            StageError::UnsafeFileType(_) | StageError::LimitExceeded(_) => err,
            _ => StageError::CorruptManifest("missing or unreadable package.json"),
        })?;
    let package: RawPackage = serde_json::from_slice(&package_bytes)
        .map_err(|_| StageError::CorruptManifest("invalid package.json"))?;
    if !displayable(&package.version) {
        return Err(StageError::CorruptManifest("invalid package version"));
    }

    let dist_dir = dir.join("dist");
    let dist_meta = fs::symlink_metadata(&dist_dir)
        .map_err(|_| StageError::CorruptManifest("missing dist directory"))?;
    if dist_meta.file_type().is_symlink() || !dist_meta.is_dir() {
        return Err(StageError::UnsafeFileType("dist directory"));
    }
    let entry_bytes = read_regular_bounded(&dist_dir.join("index.js"), MAX_ENTRY_BYTES)
        .map_err(|err| match err {
            StageError::UnsafeFileType(_) | StageError::LimitExceeded(_) => err,
            _ => StageError::CorruptManifest("missing or unreadable dist/index.js"),
        })?;
    let entry_text = std::str::from_utf8(&entry_bytes)
        .map_err(|_| StageError::CorruptManifest("dist/index.js is not valid UTF-8"))?;
    if entry_text.trim().is_empty() {
        return Err(StageError::CorruptManifest("empty dist/index.js"));
    }

    let mut scan = TreeScan::default();
    let mut prefix = Vec::new();
    scan.walk(dir, &mut prefix, 0)?;
    scan.files.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    hasher.update(TREE_DIGEST_DOMAIN);
    for (rel_bytes, len, digest) in &scan.files {
        hasher.update((rel_bytes.len() as u64).to_le_bytes());
        hasher.update(rel_bytes);
        hasher.update(b"\0");
        hasher.update(len.to_le_bytes());
        hasher.update(digest);
    }

    Ok(PackageIdentity {
        name: manifest.name,
        version: package.version,
        api_version,
        root,
        author,
        sha256: hex_lower(&hasher.finalize()),
        file_count: scan.files.len(),
        total_bytes: scan.total_bytes,
    })
}

#[derive(Default)]
struct TreeScan {
    dir_count: usize,
    total_bytes: u64,
    files: Vec<(Vec<u8>, u64, [u8; 32])>,
}

impl TreeScan {
    fn walk(
        &mut self,
        dir: &Path,
        prefix: &mut Vec<OsString>,
        depth: usize,
    ) -> Result<(), StageError> {
        if depth > MAX_STAGE_DEPTH {
            return Err(StageError::LimitExceeded("directory depth"));
        }
        let mut entries = Vec::new();
        for item in fs::read_dir(dir).map_err(io_err)? {
            let item = item.map_err(io_err)?;
            let ft = item.file_type().map_err(io_err)?;
            entries.push((item.file_name(), ft));
        }
        entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        for (name, ft) in entries {
            if ft.is_symlink() {
                return Err(StageError::UnsafeFileType("symlink in package"));
            }
            let child_path = dir.join(&name);
            if ft.is_dir() {
                self.dir_count += 1;
                if self.dir_count > MAX_STAGE_DIRS {
                    return Err(StageError::LimitExceeded("directory count"));
                }
                let meta = fs::symlink_metadata(&child_path).map_err(io_err)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(StageError::UnsafeFileType("directory"));
                }
                prefix.push(name);
                self.walk(&child_path, prefix, depth + 1)?;
                prefix.pop();
            } else if ft.is_file() {
                if self.files.len() >= MAX_STAGE_FILES {
                    return Err(StageError::LimitExceeded("file count"));
                }
                let remaining = MAX_STAGE_TOTAL_BYTES.saturating_sub(self.total_bytes);
                let (digest, len) =
                    hash_regular_bounded(&child_path, MAX_STAGE_FILE_BYTES.min(remaining))?;
                self.total_bytes = self.total_bytes.saturating_add(len);
                prefix.push(name);
                self.files.push((join_rel_bytes(prefix), len, digest));
                prefix.pop();
            } else {
                return Err(StageError::UnsafeFileType("special file in package"));
            }
        }
        Ok(())
    }
}

fn stage_verified_tree(src: &Path, dst: &Path, expected: &PackageIdentity) -> Result<PackageIdentity, StageError> {
    // Ownership begins only after exclusive creation. A pre-existing work slot
    // belongs to someone else, even if its generated name happens to collide.
    DirBuilder::new().mode(0o755).create(dst).map_err(io_err)?;
    let mut work = WorkDirGuard(Some(dst.to_owned()));
    let result = (|| {
        let (mut dirs, mut files, mut bytes) = (0, 0, 0);
        copy_dir_recursive(src, dst, 0, &mut dirs, &mut files, &mut bytes)?;
        let readback = inspect_package_dir(dst)?;
        if &readback != expected { return Err(StageError::DigestMismatch); }
        Ok(readback)
    })();
    if result.is_err() {
        fs::remove_dir_all(dst).map_err(io_err)?;
    }
    // The confirmed copy is now owned by the return plan. On panic or cleanup
    // failure the guard still drops only this private candidate.
    work.0.take();
    result
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    depth: usize,
    dir_count: &mut usize,
    file_count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), StageError> {
    if depth > MAX_STAGE_DEPTH {
        return Err(StageError::LimitExceeded("directory depth"));
    }
    let src_meta = fs::symlink_metadata(src).map_err(io_err)?;
    if src_meta.file_type().is_symlink() || !src_meta.is_dir() {
        return Err(StageError::UnsafeFileType("source directory"));
    }
    if depth != 0 {
        DirBuilder::new().mode(0o755).create(dst).map_err(io_err)?;
    }

    let mut entries = Vec::new();
    for item in fs::read_dir(src).map_err(io_err)? {
        let item = item.map_err(io_err)?;
        let ft = item.file_type().map_err(io_err)?;
        entries.push((item.file_name(), ft));
    }
    entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    for (name, ft) in entries {
        if ft.is_symlink() {
            return Err(StageError::UnsafeFileType("symlink in package"));
        }
        let child_src = src.join(&name);
        let child_dst = dst.join(&name);
        if ft.is_dir() {
            *dir_count += 1;
            if *dir_count > MAX_STAGE_DIRS {
                return Err(StageError::LimitExceeded("directory count"));
            }
            copy_dir_recursive(
                &child_src,
                &child_dst,
                depth + 1,
                dir_count,
                file_count,
                total_bytes,
            )?;
        } else if ft.is_file() {
            *file_count += 1;
            if *file_count > MAX_STAGE_FILES {
                return Err(StageError::LimitExceeded("file count"));
            }
            let remaining = MAX_STAGE_TOTAL_BYTES.saturating_sub(*total_bytes);
            let copied = copy_regular_file(
                &child_src,
                &child_dst,
                MAX_STAGE_FILE_BYTES.min(remaining),
            )?;
            *total_bytes = total_bytes.saturating_add(copied);
            #[cfg(test)]
            if FAIL_PARTIAL_COPY.with(|flag| flag.replace(false)) {
                return Err(StageError::Io("fixture: interrupted after first private copy".into()));
            }
        } else {
            return Err(StageError::UnsafeFileType("special file in package"));
        }
    }
    sync_dir_best_effort(dst);
    Ok(())
}

fn copy_regular_file(src: &Path, dst: &Path, limit: u64) -> Result<u64, StageError> {
    let mut reader = open_regular_readonly(src, limit)?;
    let src_meta = reader.metadata().map_err(io_err)?;
    // Strip SUID/SGID/sticky and group/world write bits; preserve safe rx bits.
    let mode = (src_meta.mode() & 0o755) | 0o600;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(mode)
        .open(dst)
        .map_err(io_err)?;

    let mut buf = [0u8; 16 * 1024];
    let mut copied = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        copied = copied.saturating_add(n as u64);
        if copied > limit {
            return Err(StageError::LimitExceeded("file size"));
        }
        writer.write_all(&buf[..n]).map_err(io_err)?;
    }
    writer.sync_all().map_err(io_err)?;
    let _ = fs::set_permissions(dst, fs::Permissions::from_mode(mode));
    Ok(copied)
}

fn open_regular_readonly(path: &Path, limit: u64) -> Result<File, StageError> {
    let link_meta = fs::symlink_metadata(path).map_err(io_err)?;
    if link_meta.file_type().is_symlink() || !link_meta.is_file() {
        return Err(StageError::UnsafeFileType("file"));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| match err.raw_os_error() {
            Some(libc::ELOOP) => StageError::UnsafeFileType("symlink"),
            _ => io_err(err),
        })?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(StageError::UnsafeFileType("non-regular or hardlinked file"));
    }
    if meta.len() > limit {
        return Err(StageError::LimitExceeded("file size"));
    }
    Ok(file)
}

fn read_regular_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, StageError> {
    let file = open_regular_readonly(path, limit)?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data).map_err(io_err)?;
    if data.len() as u64 > limit {
        return Err(StageError::LimitExceeded("file size"));
    }
    Ok(data)
}

fn hash_regular_bounded(path: &Path, limit: u64) -> Result<([u8; 32], u64), StageError> {
    let mut file = open_regular_readonly(path, limit)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limit {
            return Err(StageError::LimitExceeded("file size"));
        }
        hasher.update(&buf[..n]);
    }
    Ok((<[u8; 32]>::from(hasher.finalize()), total))
}

fn verify_plugins_root(plugins_root: &Path) -> Result<(), StageError> {
    let meta = fs::symlink_metadata(plugins_root).map_err(io_err)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(StageError::UnsafeFileType("plugins root"));
    }
    Ok(())
}

fn ensure_no_duplicate_name(
    plugins_root: &Path,
    plugin_name: &str,
    allowed_dir_name: Option<&str>,
) -> Result<(), StageError> {
    let mut count = 0usize;
    for item in fs::read_dir(plugins_root).map_err(io_err)? {
        count += 1;
        if count > MAX_PLUGINS * 4 {
            return Err(StageError::LimitExceeded("plugins directory entries"));
        }
        let item = item.map_err(io_err)?;
        let leaf = item.file_name();
        if leaf.as_bytes().starts_with(b".") {
            continue;
        }
        if allowed_dir_name.is_some_and(|allowed| leaf.as_bytes() == allowed.as_bytes()) {
            continue;
        }
        let ft = item.file_type().map_err(io_err)?;
        if !ft.is_dir() {
            continue;
        }
        let manifest_path = item.path().join("plugin.json");
        if let Ok(bytes) = read_regular_bounded(&manifest_path, MAX_METADATA)
            && let Ok(raw) = serde_json::from_slice::<RawNameOnly>(&bytes)
            && raw.name == plugin_name
        {
            return Err(if allowed_dir_name.is_some() {
                StageError::DuplicatePluginName
            } else {
                StageError::AlreadyInstalled
            });
        }
    }
    Ok(())
}

fn validate_target_dir_name(dir_name: &str) -> Result<(), StageError> {
    if is_npu_locked(dir_name) {
        return Err(StageError::ReadOnlyLocked);
    }
    if !valid_dir_name(dir_name) {
        return Err(StageError::InvalidDirName);
    }
    Ok(())
}

fn valid_dir_name(dir_name: &str) -> bool {
    !dir_name.is_empty()
        && dir_name.len() <= 128
        && !dir_name.starts_with('.')
        && dir_name != "."
        && dir_name != ".."
        && dir_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn valid_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn owner_tag(owner: u64) -> String {
    let mut h = Sha256::new();
    h.update(OWNER_TAG_DOMAIN);
    h.update(owner.to_le_bytes());
    hex_lower(&h.finalize())
}

fn join_rel_bytes(parts: &[OsString]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push(b'/');
        }
        out.extend_from_slice(part.as_bytes());
    }
    out
}

fn unique_token(prefix: &str) -> String {
    let seq = TX_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{prefix}-{}-{nanos:x}-{seq}", std::process::id())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn io_err(err: io::Error) -> StageError {
    StageError::Io(err.to_string())
}

struct FileRemoveGuard(Option<PathBuf>);

impl Drop for FileRemoveGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

struct ZipHashWriter<'a> {
    file: &'a mut File,
    hasher: Sha256,
    written: u64,
}

impl ZipHashWriter<'_> {
    fn write_bytes(&mut self, data: &[u8]) -> Result<(), StageError> {
        self.file.write_all(data).map_err(io_err)?;
        self.hasher.update(data);
        self.written = self
            .written
            .checked_add(data.len() as u64)
            .ok_or(StageError::LimitExceeded("canonical zip size"))?;
        Ok(())
    }
}

struct PackedZipEntry {
    archive_name: Vec<u8>,
    crc32: u32,
    size: u32,
    local_offset: u32,
    mode: u32,
}

struct ZipPacker {
    dir_prefix: String,
    dir_count: usize,
    file_count: usize,
    total_bytes: u64,
    tree_files: Vec<(Vec<u8>, u64, [u8; 32])>,
    cd_entries: Vec<PackedZipEntry>,
}

impl ZipPacker {
    fn walk_and_write(
        &mut self,
        dir: &Path,
        prefix: &mut Vec<OsString>,
        depth: usize,
        out: &mut ZipHashWriter<'_>,
    ) -> Result<(), StageError> {
        if depth > MAX_STAGE_DEPTH {
            return Err(StageError::LimitExceeded("directory depth"));
        }
        let mut entries = Vec::new();
        for item in fs::read_dir(dir).map_err(io_err)? {
            let item = item.map_err(io_err)?;
            let ft = item.file_type().map_err(io_err)?;
            entries.push((item.file_name(), ft));
        }
        entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        for (name, ft) in entries {
            if ft.is_symlink() {
                return Err(StageError::UnsafeFileType("symlink in package"));
            }
            let child_path = dir.join(&name);
            if ft.is_dir() {
                self.dir_count += 1;
                if self.dir_count > MAX_STAGE_DIRS {
                    return Err(StageError::LimitExceeded("directory count"));
                }
                let meta = fs::symlink_metadata(&child_path).map_err(io_err)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(StageError::UnsafeFileType("directory"));
                }
                prefix.push(name);
                self.walk_and_write(&child_path, prefix, depth + 1, out)?;
                prefix.pop();
            } else if ft.is_file() {
                self.file_count += 1;
                if self.file_count > MAX_STAGE_FILES {
                    return Err(StageError::LimitExceeded("file count"));
                }
                let remaining = MAX_STAGE_TOTAL_BYTES.saturating_sub(self.total_bytes);
                let file_limit = MAX_STAGE_FILE_BYTES.min(remaining);
                let file = open_regular_readonly(&child_path, file_limit)?;
                let mode = (file.metadata().map_err(io_err)?.mode() & 0o755) | 0o600;
                let mut data = Vec::new();
                file.take(file_limit + 1)
                    .read_to_end(&mut data)
                    .map_err(io_err)?;
                if data.len() as u64 > file_limit {
                    return Err(StageError::LimitExceeded("file size"));
                }
                self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);

                prefix.push(name);
                let rel_bytes = join_rel_bytes(prefix);
                prefix.pop();

                let rel_str = std::str::from_utf8(&rel_bytes)
                    .map_err(|_| StageError::UnsafeFileType("non-utf8 path in package"))?;
                if rel_str.is_empty()
                    || rel_str.starts_with('/')
                    || rel_str.contains('\\')
                    || rel_str.contains('\0')
                    || rel_str.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
                {
                    return Err(StageError::UnsafeFileType("invalid archive path"));
                }
                let archive_name = format!("{}/{rel_str}", self.dir_prefix).into_bytes();
                let name_len = u16::try_from(archive_name.len())
                    .map_err(|_| StageError::LimitExceeded("archive filename length"))?;
                let size32 = u32::try_from(data.len())
                    .map_err(|_| StageError::LimitExceeded("archive file size"))?;
                let local_offset = u32::try_from(out.written)
                    .map_err(|_| StageError::LimitExceeded("archive offset"))?;
                let crc = crc32_ieee(&data);
                let file_digest = <[u8; 32]>::from(Sha256::digest(&data));

                let mut lfh = [0u8; 30];
                lfh[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
                lfh[4..6].copy_from_slice(&20u16.to_le_bytes());
                lfh[6..8].copy_from_slice(&0x0800u16.to_le_bytes());
                lfh[8..10].copy_from_slice(&0u16.to_le_bytes());
                lfh[10..12].copy_from_slice(&0u16.to_le_bytes());
                lfh[12..14].copy_from_slice(&0x0021u16.to_le_bytes());
                lfh[14..18].copy_from_slice(&crc.to_le_bytes());
                lfh[18..22].copy_from_slice(&size32.to_le_bytes());
                lfh[22..26].copy_from_slice(&size32.to_le_bytes());
                lfh[26..28].copy_from_slice(&name_len.to_le_bytes());
                lfh[28..30].copy_from_slice(&0u16.to_le_bytes());

                out.write_bytes(&lfh)?;
                out.write_bytes(&archive_name)?;
                out.write_bytes(&data)?;

                self.tree_files
                    .push((rel_bytes, data.len() as u64, file_digest));
                self.cd_entries.push(PackedZipEntry {
                    archive_name,
                    crc32: crc,
                    size: size32,
                    local_offset,
                    mode,
                });
            } else {
                return Err(StageError::UnsafeFileType("special file in package"));
            }
        }
        Ok(())
    }
}

/// Build an immutable, deterministic, zero-TOCTOU PKZIP (STORE) archive at
/// `dest_zip` directly from the verified `src_dir` tree under top-level folder
/// `<dir_name>/`, verifying the exact canonical tree SHA-256 while packing and
/// returning the 64-char lowercase SHA-256 hex digest of the written ZIP bytes.
fn build_canonical_verified_zip(
    src_dir: &Path,
    dir_name: &str,
    expected: &PackageIdentity,
    dest_zip: &Path,
) -> Result<String, StageError> {
    validate_target_dir_name(dir_name)?;
    if is_npu_locked(&expected.name) {
        return Err(StageError::ReadOnlyLocked);
    }
    let mut guard = FileRemoveGuard(Some(dest_zip.to_path_buf()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(dest_zip)
        .map_err(io_err)?;

    let mut out = ZipHashWriter {
        file: &mut file,
        hasher: Sha256::new(),
        written: 0,
    };
    let mut packer = ZipPacker {
        dir_prefix: dir_name.to_owned(),
        dir_count: 0,
        file_count: 0,
        total_bytes: 0,
        tree_files: Vec::new(),
        cd_entries: Vec::new(),
    };
    let mut prefix = Vec::new();
    packer.walk_and_write(src_dir, &mut prefix, 0, &mut out)?;

    // Independently recompute canonical tree digest from the EXACT bytes packed.
    packer.tree_files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut tree_hasher = Sha256::new();
    tree_hasher.update(TREE_DIGEST_DOMAIN);
    for (rel_bytes, len, digest) in &packer.tree_files {
        tree_hasher.update((rel_bytes.len() as u64).to_le_bytes());
        tree_hasher.update(rel_bytes);
        tree_hasher.update(b"\0");
        tree_hasher.update(len.to_le_bytes());
        tree_hasher.update(digest);
    }
    let packed_tree_sha = hex_lower(&tree_hasher.finalize());
    if packed_tree_sha != expected.sha256
        || packer.tree_files.len() != expected.file_count
        || packer.total_bytes != expected.total_bytes
    {
        return Err(StageError::DigestMismatch);
    }

    let cd_offset = u32::try_from(out.written)
        .map_err(|_| StageError::LimitExceeded("central directory offset"))?;
    let entry_count = u16::try_from(packer.cd_entries.len())
        .map_err(|_| StageError::LimitExceeded("archive entry count"))?;

    for entry in &packer.cd_entries {
        let name_len = u16::try_from(entry.archive_name.len())
            .map_err(|_| StageError::LimitExceeded("archive filename length"))?;
        let ext_attr = (0o100_000u32 | (entry.mode & 0o755)) << 16;
        let mut cdh = [0u8; 46];
        cdh[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        cdh[4..6].copy_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
        cdh[6..8].copy_from_slice(&20u16.to_le_bytes());
        cdh[8..10].copy_from_slice(&0x0800u16.to_le_bytes());
        cdh[10..12].copy_from_slice(&0u16.to_le_bytes());
        cdh[12..14].copy_from_slice(&0u16.to_le_bytes());
        cdh[14..16].copy_from_slice(&0x0021u16.to_le_bytes());
        cdh[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
        cdh[20..24].copy_from_slice(&entry.size.to_le_bytes());
        cdh[24..28].copy_from_slice(&entry.size.to_le_bytes());
        cdh[28..30].copy_from_slice(&name_len.to_le_bytes());
        cdh[30..32].copy_from_slice(&0u16.to_le_bytes());
        cdh[32..34].copy_from_slice(&0u16.to_le_bytes());
        cdh[34..36].copy_from_slice(&0u16.to_le_bytes());
        cdh[36..38].copy_from_slice(&0u16.to_le_bytes());
        cdh[38..42].copy_from_slice(&ext_attr.to_le_bytes());
        cdh[42..46].copy_from_slice(&entry.local_offset.to_le_bytes());
        out.write_bytes(&cdh)?;
        out.write_bytes(&entry.archive_name)?;
    }

    let cd_size = u32::try_from(out.written.saturating_sub(u64::from(cd_offset)))
        .map_err(|_| StageError::LimitExceeded("central directory size"))?;
    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
    eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
    eocd[8..10].copy_from_slice(&entry_count.to_le_bytes());
    eocd[10..12].copy_from_slice(&entry_count.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    eocd[20..22].copy_from_slice(&0u16.to_le_bytes());
    out.write_bytes(&eocd)?;

    let ZipHashWriter { hasher, .. } = out;
    let zip_sha256 = hex_lower(&hasher.finalize());
    file.sync_all().map_err(io_err)?;
    file.set_permissions(fs::Permissions::from_mode(0o400))
        .map_err(io_err)?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file()
        || meta.uid() != current_uid()
        || meta.nlink() != 1
        || (meta.mode() & 0o077) != 0
    {
        return Err(StageError::UnsafeFileType("canonical stage zip permissions"));
    }
    drop(file);
    if let Some(parent) = dest_zip.parent() {
        sync_dir_best_effort(parent);
    }
    guard.0.take();
    Ok(zip_sha256)
}

fn canonical_stage_zip_uri(zip_path: &Path) -> Result<String, StageError> {
    let canonical = fs::canonicalize(zip_path).map_err(io_err)?;
    let text = canonical
        .to_str()
        .ok_or(StageError::UnsafeFileType("non-utf8 stage zip path"))?;
    if !text.starts_with('/')
        || text.contains("..")
        || text.contains('\\')
        || text.chars().any(|c| c.is_control() || c.is_whitespace())
        || !text.contains("/.aurora-stage/work/")
        || !text.ends_with(".zip")
    {
        return Err(StageError::UnsafeFileType("invalid stage zip uri"));
    }
    Ok(format!("file://{text}"))
}

#[cfg(test)]
fn rename_noreplace(a: &Path, b: &Path) -> io::Result<()> {
    rename_dirs(a, b, libc::RENAME_NOREPLACE)
}

#[cfg(test)]
fn rename_exchange(a: &Path, b: &Path) -> io::Result<()> {
    rename_dirs(a, b, RENAME_EXCHANGE)
}

#[cfg(test)]
fn rename_dirs(a: &Path, b: &Path, flags: libc::c_uint) -> io::Result<()> {
    let ca = CString::new(a.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "nul in path"))?;
    let cb = CString::new(b.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "nul in path"))?;
    // SAFETY: Both pointers refer to live NUL-terminated C strings.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            flags,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
fn atomic_swap_dirs(staged_dir: &Path, live_dir: &Path) -> Result<(), StageError> {
    // Never move live out of the way as a fallback. Readers must see the old
    // or the new verified directory, even on interruption. Unsupported filesystems
    // reject the change with both originals still in place.
    rename_exchange(staged_dir, live_dir).map_err(io_err)
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
    {
        let _ = file.sync_all();
    }
}

struct LockedStagingDir {
    dir: OwnedFd,
}

impl Drop for LockedStagingDir {
    fn drop(&mut self) {
        // SAFETY: `self.dir` is a valid open directory fd owned by `self`.
        unsafe {
            libc::flock(self.dir.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn current_uid() -> libc::uid_t {
    // SAFETY: `geteuid()` has no preconditions and never fails.
    unsafe { libc::geteuid() }
}

fn fstat_fd(fd: &OwnedFd) -> Result<libc::stat, StageError> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is valid and `st` points to writable `libc::stat` storage.
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return Err(io_err(io::Error::last_os_error()));
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

fn is_private_dir(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
        && st.st_uid == current_uid()
        && (st.st_mode & 0o077) == 0
}

fn is_private_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && st.st_uid == current_uid()
        && (st.st_mode & 0o077) == 0
        && st.st_nlink == 1
        && st.st_size >= 0
        && (st.st_size as u64) <= MAX_STATE_BYTES
}

fn open_private_dir(path: &Path) -> Result<Option<(OwnedFd, libc::stat)>, StageError> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| StageError::UnsafeFileType("staging path"))?;
    // SAFETY: `cpath` is a live NUL-terminated C string.
    let raw = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(StageError::UnsafeFileType("staging directory"))
        };
    }
    // SAFETY: `open` returned a freshly owned fd.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_dir(&st) {
        return Err(StageError::UnsafeFileType("staging directory permissions"));
    }
    Ok(Some((fd, st)))
}

fn ensure_private_subdir(root: &Path, name: &str) -> Result<(), StageError> {
    let path = root.join(name);
    if open_private_dir(&path)?.is_some() {
        return Ok(());
    }
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(err) => return Err(io_err(err)),
    }
    open_private_dir(&path)?
        .ok_or(StageError::UnsafeFileType("staging subdirectory"))?;
    Ok(())
}

fn flock_fd(fd: &OwnedFd, exclusive: bool) -> Result<(), StageError> {
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    loop {
        // SAFETY: `fd` is a valid open directory descriptor.
        if unsafe { libc::flock(fd.as_raw_fd(), op) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(io_err(err));
        }
    }
}

fn open_locked_staging_dir(
    staging_root: &Path,
    create: bool,
    exclusive: bool,
) -> Result<Option<LockedStagingDir>, StageError> {
    let opened = match open_private_dir(staging_root)? {
        Some(pair) => pair,
        None if !create => return Ok(None),
        None => {
            if let Some(parent) = staging_root.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                fs::create_dir_all(parent).map_err(io_err)?;
            }
            match DirBuilder::new().mode(0o700).create(staging_root) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(io_err(err)),
            }
            open_private_dir(staging_root)?
                .ok_or(StageError::UnsafeFileType("staging directory"))?
        }
    };
    let (fd, initial_st) = opened;
    flock_fd(&fd, exclusive)?;
    let locked = LockedStagingDir { dir: fd };

    let live_st = fstat_fd(&locked.dir)?;
    let path_meta = fs::symlink_metadata(staging_root).map_err(io_err)?;
    if !is_private_dir(&live_st)
        || live_st.st_nlink == 0
        || live_st.st_dev != initial_st.st_dev
        || live_st.st_ino != initial_st.st_ino
        || path_meta.file_type().is_symlink()
        || path_meta.dev() != live_st.st_dev
        || path_meta.ino() != live_st.st_ino
    {
        return Err(StageError::UnsafeFileType("staging directory race"));
    }
    Ok(Some(locked))
}

fn validate_identity(id: &PackageIdentity) -> Result<(), StageError> {
    if is_npu_locked(&id.name) {
        return Err(StageError::ReadOnlyLocked);
    }
    if !displayable(&id.name)
        || !displayable(&id.version)
        || !matches!(id.api_version, 0 | 1 | 2 | 3)
        || !valid_hex64(&id.sha256)
        || id.file_count == 0
        || id.file_count > MAX_STAGE_FILES
        || id.total_bytes > MAX_STAGE_TOTAL_BYTES
    {
        return Err(StageError::StateCorrupt);
    }
    if let Some(author) = &id.author
        && !displayable(author)
    {
        return Err(StageError::StateCorrupt);
    }
    Ok(())
}

fn validate_state(state: &StagingState) -> Result<(), StageError> {
    if state.format != STATE_FORMAT_VERSION || state.plugins.len() > MAX_PLUGINS {
        return Err(StageError::StateCorrupt);
    }
    let mut dir_names = BTreeSet::new();
    let mut backup_ids = BTreeSet::new();
    for (key, record) in &state.plugins {
        if is_npu_locked(key)
            || is_npu_locked(&record.plugin_name)
            || is_npu_locked(&record.dir_name)
            || record.backup.as_ref().is_some_and(|backup| {
                is_npu_locked(&backup.backup_id)
                    || is_npu_locked(&backup.dir_name)
                    || is_npu_locked(&backup.identity.name)
            })
        {
            return Err(StageError::ReadOnlyLocked);
        }
        if key != &record.plugin_name
            || !valid_dir_name(&record.dir_name)
            || !dir_names.insert(record.dir_name.as_str())
            || record.active.name != record.plugin_name
            || record.grant_epoch == u64::MAX
            || record.cleared_owner_epochs.len() > MAX_CLEARED_OWNERS
        {
            return Err(StageError::StateCorrupt);
        }
        validate_identity(&record.active)?;
        for (owner_hash, epoch) in &record.cleared_owner_epochs {
            if !valid_hex64(owner_hash) || *epoch > record.grant_epoch {
                return Err(StageError::StateCorrupt);
            }
        }
        if let Some(backup) = &record.backup {
            if !valid_dir_name(&backup.backup_id)
                || !backup_ids.insert(backup.backup_id.as_str())
                || backup.dir_name != record.dir_name
                || backup.identity.name != record.plugin_name
                || backup.identity == record.active
            {
                return Err(StageError::StateCorrupt);
            }
            validate_identity(&backup.identity)?;
        }
    }
    Ok(())
}

fn load_state_locked(dir_fd: &OwnedFd) -> Result<StagingState, StageError> {
    let name = CString::new(STATE_FILE).map_err(|_| StageError::StateCorrupt)?;
    // SAFETY: `dir_fd` is valid and `name` is NUL-terminated.
    let raw = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ENOENT) {
            Ok(StagingState::empty())
        } else {
            Err(StageError::StateCorrupt)
        };
    }
    // SAFETY: `openat` succeeded and returned an owned fd.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_file(&st) {
        return Err(StageError::StateCorrupt);
    }
    let file = File::from(fd);
    let mut data = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| StageError::StateCorrupt)?;
    if data.len() as u64 > MAX_STATE_BYTES {
        return Err(StageError::StateCorrupt);
    }
    let state: StagingState = serde_json::from_slice(&data).map_err(|_| StageError::StateCorrupt)?;
    validate_state(&state)?;
    Ok(state)
}

fn save_state_locked(dir_fd: &OwnedFd, state: &StagingState) -> Result<(), StageError> {
    #[cfg(test)]
    if take_save_failure() {
        return Err(StageError::Io("injected state save failure".to_owned()));
    }
    validate_state(state)?;
    let bytes = serde_json::to_vec(state).map_err(|_| StageError::StateCorrupt)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(StageError::LimitExceeded("state file"));
    }
    let target = CString::new(STATE_FILE).map_err(|_| StageError::StateCorrupt)?;
    let tmp = CString::new(format!(".{}.json", unique_token("state-tmp")))
        .map_err(|_| StageError::StateCorrupt)?;
    // SAFETY: `dir_fd` is valid and `tmp` is NUL-terminated.
    let raw = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw < 0 {
        return Err(io_err(io::Error::last_os_error()));
    }
    // SAFETY: `openat` returned a newly created owned fd.
    let mut handle = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    if let Err(err) = handle.write_all(&bytes).and_then(|()| {
        #[cfg(test)]
        if FAIL_WRITTEN_STATE_SYNC.with(|flag| flag.replace(false)) {
            return Err(io::Error::other("fixture: temporary state sync interrupted"));
        }
        handle.sync_all()
    }) {
        drop(handle);
        // SAFETY: `dir_fd` and `tmp` are valid.
        unsafe {
            libc::unlinkat(dir_fd.as_raw_fd(), tmp.as_ptr(), 0);
        }
        return Err(io_err(err));
    }
    drop(handle);
    // SAFETY: `dir_fd`, `tmp`, and `target` are valid.
    if unsafe {
        libc::renameat(
            dir_fd.as_raw_fd(),
            tmp.as_ptr(),
            dir_fd.as_raw_fd(),
            target.as_ptr(),
        )
    } != 0
    {
        let err = io::Error::last_os_error();
        // SAFETY: `dir_fd` and `tmp` are valid.
        unsafe {
            libc::unlinkat(dir_fd.as_raw_fd(), tmp.as_ptr(), 0);
        }
        return Err(io_err(err));
    }
    // SAFETY: `dir_fd` is a valid directory descriptor.
    let _ = unsafe { libc::fsync(dir_fd.as_raw_fd()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;

    #[test]
    fn failed_upgrade_recovery_binds_digest_target_and_reconciled_grants() {
        let old = PackageIdentity { name: "Fixture".into(), version: "1".into(), api_version: 1, root: false,
            author: None, sha256: "a".repeat(64), file_count: 3, total_bytes: 30 };
        let failed = CommitOutcome { operation: Operation::Upgrade, plugin_name: old.name.clone(), dir_name: "fixture-dir".into(),
            active: PackageIdentity { version: "2".into(), sha256: "b".repeat(64), ..old.clone() },
            backup: Some(BackupRecord { backup_id: "backup-1".into(), dir_name: "fixture-dir".into(), identity: old.clone(), created_unix_secs: 0 }),
            grants: GrantInvalidation::NotRequired };
        let ok = CommitOutcome { operation: Operation::Rollback, active: old, backup: None, ..failed.clone() };
        assert!(ok.confirms_failed_upgrade(&failed));
        for bad in [
            CommitOutcome { dir_name: "other".into(), ..ok.clone() },
            CommitOutcome { grants: GrantInvalidation::DeferredNoOwner, ..ok.clone() },
            CommitOutcome { grants: GrantInvalidation::Incomplete { revoked: 1, failed: 1 }, ..ok.clone() },
            CommitOutcome { active: failed.active.clone(), ..ok.clone() },
        ] {
            assert!(!bad.confirms_failed_upgrade(&failed));
        }
        let pending = CommitOutcome { grants: GrantInvalidation::DeferredNoOwner, ..ok.clone() };
        assert_eq!(pending.disk_recovery(&failed), DiskRecovery::RestoredGrantsPending);
        assert_eq!(ok.disk_recovery(&failed), DiskRecovery::Restored);
        let mut changed_bytes = ok;
        changed_bytes.active.sha256 = "c".repeat(64);
        assert!(!changed_bytes.confirms_failed_upgrade(&failed));
        assert_eq!(changed_bytes.disk_recovery(&failed), DiskRecovery::Unconfirmed);
    }

    struct MockGrantStore {
        entries: RefCell<BTreeMap<u64, Vec<grants::Entry>>>,
        fail_revoke: RefCell<bool>,
    }

    impl MockGrantStore {
        fn new() -> Self {
            Self {
                entries: RefCell::new(BTreeMap::new()),
                fail_revoke: RefCell::new(false),
            }
        }

        fn insert(&self, owner: u64, name: &str, version: &str, method: &str, id: &str) {
            self.entries.borrow_mut().entry(owner).or_default().push(grants::Entry {
                name: name.to_owned(),
                version: version.to_owned(),
                method: method.to_owned(),
                root: false,
                id: id.to_owned(),
            });
        }

        fn set_fail_revoke(&self, fail: bool) {
            *self.fail_revoke.borrow_mut() = fail;
        }

        fn count_for(&self, owner: u64, plugin_name: &str) -> usize {
            self.entries
                .borrow()
                .get(&owner)
                .map_or(0, |list| list.iter().filter(|e| e.name == plugin_name).count())
        }
    }

    impl GrantStore for MockGrantStore {
        fn list(&self, owner: u64) -> Option<Vec<grants::Entry>> {
            Some(self.entries.borrow().get(&owner).cloned().unwrap_or_default())
        }

        fn revoke_outcome(&self, owner: u64, id: &str) -> grants::RevokeOutcome {
            if *self.fail_revoke.borrow() {
                return grants::RevokeOutcome::Failed;
            }
            let mut map = self.entries.borrow_mut();
            let Some(list) = map.get_mut(&owner) else {
                return grants::RevokeOutcome::NotFound;
            };
            let before = list.len();
            list.retain(|entry| entry.id != id);
            if list.len() != before {
                grants::RevokeOutcome::Removed
            } else {
                grants::RevokeOutcome::NotFound
            }
        }
    }

    fn write_plugin_fixture(
        dir: &Path,
        name: &str,
        version: &str,
        root: bool,
        script_body: &str,
    ) {
        fs::create_dir_all(dir.join("dist")).unwrap();
        let flags = if root { r#"["root"]"# } else { "[]" };
        let manifest = format!(
            r#"{{"name":"{name}","api_version":1,"author":"Aurora QA","flags":{flags}}}"#
        );
        let package = format!(r#"{{"version":"{version}"}}"#);
        fs::write(dir.join("plugin.json"), manifest).unwrap();
        fs::write(dir.join("package.json"), package).unwrap();
        fs::write(dir.join("dist/index.js"), script_body).unwrap();
    }

    fn setup_homebrew() -> (tempfile::TempDir, PluginLifecycle) {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("plugins")).unwrap();
        let lifecycle = PluginLifecycle::for_homebrew(tmp.path());
        (tmp, lifecycle)
    }

    #[test]
    fn install_preview_and_commit_persists_state_and_cleans_cancelled_stage() {
        let (tmp, lifecycle) = setup_homebrew();
        let src = tmp.path().join("src-powertools-v1");
        write_plugin_fixture(&src, "PowerTools", "1.0.0", false, "export default 1;");
        let digest = compute_package_digest(&src).unwrap();

        let cancelled = lifecycle
            .preview_install(&src, "powertools", &digest)
            .unwrap();
        let preview = cancelled.preview().clone();
        assert_eq!(preview.operation, Operation::Install);
        assert_eq!(preview.plugin_name, "PowerTools");
        assert_eq!(preview.dir_name, "powertools");
        assert!(preview.current.is_none());
        assert_eq!(preview.target.version, "1.0.0");
        assert_eq!(preview.target.sha256, digest);
        assert!(!preview.will_create_backup);
        assert!(preview.will_invalidate_grants);
        assert!(!preview.requests_root);

        let work_path = cancelled.staged_dir.clone().unwrap();
        assert!(work_path.exists());
        drop(cancelled);
        assert!(!work_path.exists());
        assert!(!tmp.path().join("plugins/powertools").exists());

        let store = MockGrantStore::new();
        let plan = lifecycle
            .preview_install(&src, "powertools", &digest)
            .unwrap();
        let outcome = plan.commit_with_grants(Some(77), &store).unwrap();
        assert_eq!(outcome.operation, Operation::Install);
        assert_eq!(outcome.active.version, "1.0.0");
        assert_eq!(outcome.active.sha256, digest);
        assert!(outcome.backup.is_none());
        assert_eq!(outcome.grants, GrantInvalidation::Cleared { revoked: 0 });
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 1;"
        );

        let state_path = tmp.path().join(".aurora-stage/state.json");
        assert_eq!(fs::symlink_metadata(&state_path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::symlink_metadata(tmp.path().join(".aurora-stage"))
                .unwrap()
                .mode()
                & 0o777,
            0o700
        );

        let loaded = lifecycle.load_state().unwrap();
        let record = loaded.plugins.get("PowerTools").unwrap();
        assert_eq!(record.active.version, "1.0.0");
        assert_eq!(record.active.sha256, digest);
        assert_eq!(record.transition_count, 1);

        assert_eq!(
            lifecycle.preview_install(&src, "powertools", &digest).err(),
            Some(StageError::AlreadyInstalled)
        );
    }

    #[test]
    fn upgrade_preserves_rollback_backup_and_restores_atomically() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        let src_v1 = tmp.path().join("src-v1");
        write_plugin_fixture(&src_v1, "PowerTools", "1.0.0", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        lifecycle
            .preview_install(&src_v1, "powertools", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(10), &store)
            .unwrap();

        let src_v2 = tmp.path().join("src-v2");
        write_plugin_fixture(&src_v2, "PowerTools", "2.0.0", true, "export default 'v2';");
        let digest_v2 = compute_package_digest(&src_v2).unwrap();

        let upgrade = lifecycle
            .preview_upgrade(&src_v2, "powertools", &digest_v2)
            .unwrap();
        assert_eq!(upgrade.preview().operation, Operation::Upgrade);
        assert_eq!(upgrade.preview().current.as_ref().unwrap().version, "1.0.0");
        assert_eq!(upgrade.preview().target.version, "2.0.0");
        assert!(upgrade.preview().will_create_backup);
        assert!(upgrade.preview().requests_root);
        assert!(upgrade.preview().root_escalated);

        let upgraded = upgrade.commit_with_grants(Some(10), &store).unwrap();
        assert_eq!(upgraded.active.version, "2.0.0");
        assert_eq!(upgraded.active.sha256, digest_v2);
        let backup = upgraded.backup.expect("upgrade must preserve rollback backup");
        assert_eq!(backup.identity.version, "1.0.0");
        assert_eq!(backup.identity.sha256, digest_v1);
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v2';"
        );
        let backup_dir = tmp
            .path()
            .join(".aurora-stage/backups")
            .join(&backup.backup_id);
        assert_eq!(
            fs::read_to_string(backup_dir.join("dist/index.js")).unwrap(),
            "export default 'v1';"
        );

        let rollback = lifecycle.preview_rollback("PowerTools").unwrap();
        assert_eq!(rollback.preview().operation, Operation::Rollback);
        assert_eq!(rollback.preview().current.as_ref().unwrap().version, "2.0.0");
        assert_eq!(rollback.preview().target.version, "1.0.0");
        assert!(rollback.preview().will_invalidate_grants);

        let restored = rollback.commit_with_grants(Some(10), &store).unwrap();
        assert_eq!(restored.operation, Operation::Rollback);
        assert_eq!(restored.active.version, "1.0.0");
        assert_eq!(restored.active.sha256, digest_v1);
        assert!(restored.backup.is_none());
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v1';"
        );
        assert!(!backup_dir.exists());

        assert_eq!(
            lifecycle.preview_rollback("PowerTools").err(),
            Some(StageError::NoRollbackBackup)
        );
    }

    #[test]
    fn corrupt_manifests_tampered_digests_and_symlinks_fail_closed() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        // Corrupt JSON manifest.
        let bad_json = tmp.path().join("bad-json");
        fs::create_dir_all(bad_json.join("dist")).unwrap();
        fs::write(bad_json.join("plugin.json"), "{not-json").unwrap();
        fs::write(bad_json.join("package.json"), r#"{"version":"1.0.0"}"#).unwrap();
        fs::write(bad_json.join("dist/index.js"), "export default 1;").unwrap();
        assert!(matches!(
            compute_package_digest(&bad_json),
            Err(StageError::CorruptManifest(_))
        ));

        // Bidi override in manifest name.
        let bad_bidi = tmp.path().join("bad-bidi");
        write_plugin_fixture(&bad_bidi, "Evil\u{202e}Plugin", "1.0.0", false, "export default 1;");
        assert!(matches!(
            compute_package_digest(&bad_bidi),
            Err(StageError::CorruptManifest(_))
        ));

        // Unsupported api_version (4+ rejected; 0, 2 and 3 accepted).
        let bad_api = tmp.path().join("bad-api");
        fs::create_dir_all(bad_api.join("dist")).unwrap();
        fs::write(bad_api.join("plugin.json"), r#"{"name":"Tool","api_version":4}"#).unwrap();
        fs::write(bad_api.join("package.json"), r#"{"version":"1.0.0"}"#).unwrap();
        fs::write(bad_api.join("dist/index.js"), "export default 1;").unwrap();
        assert!(matches!(
            compute_package_digest(&bad_api),
            Err(StageError::CorruptManifest(_))
        ));

        for api_ver in [0u32, 2u32, 3u32] {
            let ok_api = tmp.path().join(format!("ok-api-{api_ver}"));
            fs::create_dir_all(ok_api.join("dist")).unwrap();
            fs::write(
                ok_api.join("plugin.json"),
                format!(r#"{{"name":"ToolV{api_ver}","api_version":{api_ver}}}"#),
            )
            .unwrap();
            fs::write(ok_api.join("package.json"), r#"{"version":"1.0.0"}"#).unwrap();
            fs::write(ok_api.join("dist/index.js"), "export default 1;").unwrap();
            assert!(
                compute_package_digest(&ok_api).is_ok(),
                "api_version {api_ver} must be accepted by staging"
            );
        }

        // Empty dist/index.js.
        let empty_entry = tmp.path().join("empty-entry");
        write_plugin_fixture(&empty_entry, "Tool", "1.0.0", false, "   \n");
        assert!(matches!(
            compute_package_digest(&empty_entry),
            Err(StageError::CorruptManifest(_))
        ));

        // Symlink inside package.
        let symlink_pkg = tmp.path().join("symlink-pkg");
        write_plugin_fixture(&symlink_pkg, "Tool", "1.0.0", false, "export default 1;");
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "secret").unwrap();
        symlink(&outside, symlink_pkg.join("leak.txt")).unwrap();
        assert!(matches!(
            compute_package_digest(&symlink_pkg),
            Err(StageError::UnsafeFileType(_))
        ));

        // Digest mismatch rejects install without touching plugins_root.
        let valid_v1 = tmp.path().join("valid-v1");
        write_plugin_fixture(&valid_v1, "Tool", "1.0.0", false, "export default 1;");
        let digest_v1 = compute_package_digest(&valid_v1).unwrap();
        let wrong_digest = "0".repeat(64);
        assert_eq!(
            lifecycle.preview_install(&valid_v1, "tool", &wrong_digest).err(),
            Some(StageError::DigestMismatch)
        );
        assert!(!tmp.path().join("plugins/tool").exists());

        // Post-preview tamper of staged copy is caught on commit.
        let plan = lifecycle.preview_install(&valid_v1, "tool", &digest_v1).unwrap();
        fs::write(
            plan.staged_dir.as_ref().unwrap().join("dist/index.js"),
            "export default 'tampered';",
        )
        .unwrap();
        assert_eq!(
            plan.commit_with_grants(Some(1), &store).err(),
            Some(StageError::DigestMismatch)
        );
        assert!(!tmp.path().join("plugins/tool").exists());

        // Tampered rollback backup is rejected and leaves live v2 intact.
        lifecycle
            .preview_install(&valid_v1, "tool", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(1), &store)
            .unwrap();
        let valid_v2 = tmp.path().join("valid-v2");
        write_plugin_fixture(&valid_v2, "Tool", "2.0.0", false, "export default 2;");
        let digest_v2 = compute_package_digest(&valid_v2).unwrap();
        let upgraded = lifecycle
            .preview_upgrade(&valid_v2, "tool", &digest_v2)
            .unwrap()
            .commit_with_grants(Some(1), &store)
            .unwrap();
        let backup_id = upgraded.backup.unwrap().backup_id;
        fs::write(
            tmp.path()
                .join(".aurora-stage/backups")
                .join(backup_id)
                .join("dist/index.js"),
            "export default 'corrupted-backup';",
        )
        .unwrap();
        assert_eq!(
            lifecycle.preview_rollback("Tool").err(),
            Some(StageError::DigestMismatch)
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/tool/dist/index.js")).unwrap(),
            "export default 2;"
        );
    }

    #[test]
    fn odin3_npu_power_read_only_lock_cannot_be_weakened() {
        let (tmp, lifecycle) = setup_homebrew();

        assert!(is_npu_locked("Odin3 NPU Power"));
        assert!(is_npu_locked("odin3 npu power"));
        assert!(is_npu_locked("odin3-npu-power"));
        assert!(is_npu_locked("NPU Control"));
        assert!(!is_npu_locked("InputPlumber"));
        assert!(!is_npu_locked("PowerTools"));

        // Install of Odin3 NPU Power is rejected fail-closed.
        let npu_src = tmp.path().join("src-npu");
        write_plugin_fixture(&npu_src, ODIN3_NPU_POWER, "0.2.0", false, "export default 2;");
        assert_eq!(
            compute_package_digest(&npu_src).err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle
                .preview_install(&npu_src, "safe-dir", &"a".repeat(64))
                .err(),
            Some(StageError::ReadOnlyLocked)
        );

        // Even an ordinary plugin targeting an NPU-named directory is rejected.
        let normal_src = tmp.path().join("src-normal");
        write_plugin_fixture(&normal_src, "PowerTools", "1.0.0", false, "export default 1;");
        let normal_digest = compute_package_digest(&normal_src).unwrap();
        assert_eq!(
            lifecycle
                .preview_install(&normal_src, "odin3-npu-power", &normal_digest)
                .err(),
            Some(StageError::ReadOnlyLocked)
        );

        // Pre-installed Odin3 NPU Power cannot be upgraded even via a renamed manifest.
        let live_npu = tmp.path().join("plugins/power-slot");
        write_plugin_fixture(&live_npu, ODIN3_NPU_POWER, "0.1.1", false, "export default 'locked';");
        assert_eq!(
            lifecycle
                .preview_upgrade(&normal_src, "power-slot", &normal_digest)
                .err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            fs::read_to_string(live_npu.join("dist/index.js")).unwrap(),
            "export default 'locked';"
        );

        // Rollback on Odin3 NPU Power is rejected unconditionally.
        assert_eq!(
            lifecycle.preview_rollback(ODIN3_NPU_POWER).err(),
            Some(StageError::ReadOnlyLocked)
        );

        // Tampering state.json to inject an NPU record fails closed on load.
        let (tmp_tamper, lifecycle_tamper) = setup_homebrew();
        let stage_dir = tmp_tamper.path().join(".aurora-stage");
        DirBuilder::new().mode(0o700).create(&stage_dir).unwrap();
        let fake_state = StagingState {
            format: STATE_FORMAT_VERSION,
            plugins: BTreeMap::from([(
                ODIN3_NPU_POWER.to_owned(),
                PluginRecord {
                    plugin_name: ODIN3_NPU_POWER.to_owned(),
                    dir_name: "power-slot".to_owned(),
                    active: PackageIdentity {
                        name: ODIN3_NPU_POWER.to_owned(),
                        version: "0.1.1".to_owned(),
                        api_version: 1,
                        root: false,
                        author: None,
                        sha256: "b".repeat(64),
                        file_count: 3,
                        total_bytes: 128,
                    },
                    backup: None,
                    transition_count: 1,
                    grant_epoch: 1,
                    pending_grant_invalidation: false,
                    cleared_owner_epochs: BTreeMap::new(),
                    updated_unix_secs: 1,
                },
            )]),
        };
        let state_path = stage_dir.join(STATE_FILE);
        fs::write(&state_path, serde_json::to_vec(&fake_state).unwrap()).unwrap();
        fs::set_permissions(&state_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(lifecycle_tamper.load_state().err(), Some(StageError::ReadOnlyLocked));
    }

    #[test]
    fn version_and_digest_changes_invalidate_always_allow_grants_automatically() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let owner_a = 76561198000000001u64;
        let owner_b = 76561198000000002u64;

        // Install v1.0.0.
        let src_v1 = tmp.path().join("src-v1");
        write_plugin_fixture(&src_v1, "PowerTools", "1.0.0", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        lifecycle
            .preview_install(&src_v1, "powertools", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(owner_a), &store)
            .unwrap();

        // Seed Always-Allow grants for both owners plus an unrelated plugin.
        store.insert(owner_a, "PowerTools", "1.0.0", "set_tdp", &"1".repeat(64));
        store.insert(owner_a, "PowerTools", "1.0.0", "local_bridge_read", &"2".repeat(64));
        store.insert(owner_a, "CSS Loader", "1.5.0", "apply_theme", &"3".repeat(64));
        store.insert(owner_b, "PowerTools", "1.0.0", "set_tdp", &"4".repeat(64));

        // Digest-only upgrade (same version string, different code) revokes owner_a's grants.
        let src_v1_patched = tmp.path().join("src-v1-patched");
        write_plugin_fixture(
            &src_v1_patched,
            "PowerTools",
            "1.0.0",
            false,
            "export default 'v1-patched';",
        );
        let digest_v1_patched = compute_package_digest(&src_v1_patched).unwrap();
        assert_ne!(digest_v1, digest_v1_patched);
        let patched = lifecycle
            .preview_upgrade(&src_v1_patched, "powertools", &digest_v1_patched)
            .unwrap()
            .commit_with_grants(Some(owner_a), &store)
            .unwrap();
        assert_eq!(patched.grants, GrantInvalidation::Cleared { revoked: 2 });
        assert_eq!(store.count_for(owner_a, "PowerTools"), 0);
        assert_eq!(store.count_for(owner_a, "CSS Loader"), 1);

        // Version upgrade (1.0.0 -> 2.0.0) with simulated revoke failure fails closed
        // and leaves pending_grant_invalidation armed until reconcile succeeds.
        store.insert(owner_a, "PowerTools", "1.0.0", "set_tdp", &"5".repeat(64));
        store.set_fail_revoke(true);
        let src_v2 = tmp.path().join("src-v2");
        write_plugin_fixture(&src_v2, "PowerTools", "2.0.0", false, "export default 'v2';");
        let digest_v2 = compute_package_digest(&src_v2).unwrap();
        let upgraded = lifecycle
            .preview_upgrade(&src_v2, "powertools", &digest_v2)
            .unwrap()
            .commit_with_grants(Some(owner_a), &store)
            .unwrap();
        assert_eq!(
            upgraded.grants,
            GrantInvalidation::Incomplete {
                revoked: 0,
                failed: 1,
            }
        );
        assert!(
            lifecycle
                .load_state()
                .unwrap()
                .plugins
                .get("PowerTools")
                .unwrap()
                .pending_grant_invalidation
        );

        // Reconcile once the grant store recovers.
        store.set_fail_revoke(false);
        assert_eq!(
            lifecycle.reconcile_pending_grants(owner_a, &store).unwrap(),
            GrantInvalidation::Cleared { revoked: 1 }
        );
        assert_eq!(store.count_for(owner_a, "PowerTools"), 0);
        assert_eq!(
            lifecycle.reconcile_pending_grants(owner_a, &store).unwrap(),
            GrantInvalidation::NotRequired
        );

        // Rollback (2.0.0 -> 1.0.0) invalidates v2.0.0 grants automatically.
        store.insert(owner_a, "PowerTools", "2.0.0", "set_tdp", &"6".repeat(64));
        let rolled = lifecycle
            .preview_rollback("PowerTools")
            .unwrap()
            .commit_with_grants(Some(owner_a), &store)
            .unwrap();
        assert_eq!(rolled.grants, GrantInvalidation::Cleared { revoked: 1 });
        assert_eq!(store.count_for(owner_a, "PowerTools"), 0);

        // Owner B (offline during upgrade and rollback) has stale v1 grants
        // purged on reconcile so rollback cannot silently resurrect them.
        assert_eq!(store.count_for(owner_b, "PowerTools"), 1);
        assert_eq!(
            lifecycle.reconcile_pending_grants(owner_b, &store).unwrap(),
            GrantInvalidation::Cleared { revoked: 1 }
        );
        assert_eq!(store.count_for(owner_b, "PowerTools"), 0);
        assert_eq!(
            lifecycle.reconcile_pending_grants(owner_b, &store).unwrap(),
            GrantInvalidation::NotRequired
        );
        assert_eq!(store.count_for(owner_a, "CSS Loader"), 1);
    }

    fn fixture_identity(name: &str, version: &str, sha: &str) -> PackageIdentity {
        PackageIdentity {
            name: name.to_owned(),
            version: version.to_owned(),
            api_version: 1,
            root: false,
            author: None,
            sha256: sha.to_owned(),
            file_count: 3,
            total_bytes: 128,
        }
    }

    #[test]
    fn explicit_read_only_directory_prevents_upgrade_before_exchange() {
        for mode in [0o555, 0o500, 0o400, 0] {
            assert!(matches!(check_upgrade_write_mode(mode), Err(StageError::Io(_))));
        }
        assert_eq!(check_upgrade_write_mode(0o700), Ok(()));
    }

    #[test]
    fn restore_requires_both_original_directory_and_exact_reviewed_version_and_digest() {
        let id = (1, 7);
        let original = fixture_identity("Focus", "1.0", &"a".repeat(64));
        let mut changed = original.clone();
        changed.version = "1.1".to_owned();
        assert_eq!(check_restore_receipt(id, Some(id), &changed, Some(&original)), Err(StageError::DigestMismatch));
        changed = original.clone();
        changed.sha256 = "b".repeat(64);
        assert_eq!(check_restore_receipt(id, Some(id), &changed, Some(&original)), Err(StageError::DigestMismatch));
        assert_eq!(check_restore_receipt((1, 8), Some(id), &original, Some(&original)), Err(StageError::PreconditionChanged));
        assert_eq!(check_restore_receipt(id, Some(id), &original, Some(&original)), Ok(()));
    }

    fn fixture_record(
        plugin_name: &str,
        dir_name: &str,
        sha: &str,
        backup: Option<BackupRecord>,
    ) -> PluginRecord {
        PluginRecord {
            plugin_name: plugin_name.to_owned(),
            dir_name: dir_name.to_owned(),
            active: fixture_identity(plugin_name, "1.0.0", sha),
            backup,
            transition_count: 1,
            grant_epoch: 1,
            pending_grant_invalidation: false,
            cleared_owner_epochs: BTreeMap::new(),
            updated_unix_secs: 1,
        }
    }

    fn write_private_state(root: &Path, state: &StagingState) {
        let stage_dir = root.join(".aurora-stage");
        if !stage_dir.exists() {
            DirBuilder::new().mode(0o700).create(&stage_dir).unwrap();
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = stage_dir.join(STATE_FILE);
        fs::write(&path, serde_json::to_vec(state).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn assert_state_load_error(state: StagingState, expected: StageError) {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("plugins")).unwrap();
        write_private_state(tmp.path(), &state);
        let lifecycle = PluginLifecycle::for_homebrew(tmp.path());
        assert_eq!(lifecycle.load_state().err(), Some(expected));
    }

    #[test]
    fn symlink_and_path_traversal_inputs_are_rejected_at_every_boundary() {
        let (tmp, lifecycle) = setup_homebrew();
        let src = tmp.path().join("src");
        write_plugin_fixture(&src, "PowerTools", "1.0.0", false, "export default 1;");
        let digest = compute_package_digest(&src).unwrap();

        let too_long = "a".repeat(129);
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            "bad name",
            "bad\u{0000}name",
            "bad\nname",
            too_long.as_str(),
        ] {
            assert_eq!(
                lifecycle.preview_install(&src, bad, &digest).err(),
                Some(StageError::InvalidDirName),
                "install dir_name={bad:?}"
            );
            assert_eq!(
                lifecycle.preview_upgrade(&src, bad, &digest).err(),
                Some(StageError::InvalidDirName),
                "upgrade dir_name={bad:?}"
            );
        }

        // A symlinked source package root is rejected as unsafe.
        let src_link = tmp.path().join("src-link");
        symlink(&src, &src_link).unwrap();
        assert!(matches!(
            compute_package_digest(&src_link),
            Err(StageError::UnsafeFileType(_))
        ));
        assert!(matches!(
            lifecycle.preview_install(&src_link, "powertools", &digest),
            Err(StageError::UnsafeFileType(_))
        ));

        // A symlinked staging root is rejected before any state or work dir.
        let tmp_stage = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp_stage.path().join("plugins")).unwrap();
        let real_stage = tmp_stage.path().join("real-stage");
        DirBuilder::new().mode(0o700).create(&real_stage).unwrap();
        symlink(&real_stage, tmp_stage.path().join(".aurora-stage")).unwrap();
        let stage_lifecycle = PluginLifecycle::for_homebrew(tmp_stage.path());
        let src_stage = tmp_stage.path().join("src");
        write_plugin_fixture(&src_stage, "Tool", "1.0.0", false, "export default 1;");
        let digest_stage = compute_package_digest(&src_stage).unwrap();
        assert!(matches!(
            stage_lifecycle.preview_install(&src_stage, "tool", &digest_stage),
            Err(StageError::UnsafeFileType(_))
        ));
        assert_eq!(fs::read_dir(&real_stage).unwrap().count(), 0);

        // A symlinked work subdirectory is never traversed or replaced.
        let tmp_work = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp_work.path().join("plugins")).unwrap();
        let stage_root = tmp_work.path().join(".aurora-stage");
        DirBuilder::new().mode(0o700).create(&stage_root).unwrap();
        fs::set_permissions(&stage_root, fs::Permissions::from_mode(0o700)).unwrap();
        let outside_work = tmp_work.path().join("outside-work");
        DirBuilder::new().mode(0o700).create(&outside_work).unwrap();
        symlink(&outside_work, stage_root.join("work")).unwrap();
        let work_lifecycle = PluginLifecycle::for_homebrew(tmp_work.path());
        let src_work = tmp_work.path().join("src");
        write_plugin_fixture(&src_work, "Tool", "1.0.0", false, "export default 1;");
        let digest_work = compute_package_digest(&src_work).unwrap();
        assert!(matches!(
            work_lifecycle.preview_install(&src_work, "tool", &digest_work),
            Err(StageError::UnsafeFileType(_))
        ));
        assert_eq!(fs::read_dir(&outside_work).unwrap().count(), 0);

        // A symlinked live plugin directory is rejected for upgrade.
        let tmp_live = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp_live.path().join("plugins")).unwrap();
        let live_lifecycle = PluginLifecycle::for_homebrew(tmp_live.path());
        let live_src = tmp_live.path().join("src");
        write_plugin_fixture(&live_src, "Tool", "1.0.0", false, "export default 1;");
        let live_digest = compute_package_digest(&live_src).unwrap();
        symlink(&live_src, tmp_live.path().join("plugins/tool")).unwrap();
        assert!(matches!(
            live_lifecycle.preview_upgrade(&live_src, "tool", &live_digest),
            Err(StageError::UnsafeFileType(_))
        ));
    }

    #[test]
    fn rollback_rejects_symlinked_backups_root_and_symlinked_state_file() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        let v1 = tmp.path().join("src-v1");
        write_plugin_fixture(&v1, "PowerTools", "1.0.0", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&v1).unwrap();
        lifecycle
            .preview_install(&v1, "powertools", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(5), &store)
            .unwrap();
        let v2 = tmp.path().join("src-v2");
        write_plugin_fixture(&v2, "PowerTools", "2.0.0", false, "export default 'v2';");
        let digest_v2 = compute_package_digest(&v2).unwrap();
        lifecycle
            .preview_upgrade(&v2, "powertools", &digest_v2)
            .unwrap()
            .commit_with_grants(Some(5), &store)
            .unwrap();

        let backups = tmp.path().join(".aurora-stage").join(BACKUPS_DIR);
        let moved = tmp.path().join("moved-backups");
        fs::rename(&backups, &moved).unwrap();
        symlink(&moved, &backups).unwrap();
        assert!(matches!(
            lifecycle.preview_rollback("PowerTools"),
            Err(StageError::UnsafeFileType(_))
        ));
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v2';"
        );

        // A symlinked state.json is never followed.
        let tmp_state = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp_state.path().join("plugins")).unwrap();
        let state_lifecycle = PluginLifecycle::for_homebrew(tmp_state.path());
        let stage_dir = tmp_state.path().join(".aurora-stage");
        DirBuilder::new().mode(0o700).create(&stage_dir).unwrap();
        fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let outside = tmp_state.path().join("outside-state.json");
        fs::write(&outside, serde_json::to_vec(&StagingState::empty()).unwrap()).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, stage_dir.join(STATE_FILE)).unwrap();
        assert_eq!(state_lifecycle.load_state().err(), Some(StageError::StateCorrupt));
    }

    #[test]
    fn unreadable_or_unidentified_live_manifests_never_authorize_lifecycle_changes() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(check_live_not_npu_locked(tmp.path()).is_err());
        fs::write(tmp.path().join("plugin.json"), b"{}").unwrap();
        assert!(matches!(check_live_not_npu_locked(tmp.path()), Err(StageError::CorruptManifest(_))));
        write_plugin_fixture(tmp.path(), "InputPlumber", "1.0", false, "export default 1;");
        assert!(check_live_not_npu_locked(tmp.path()).is_ok());
        write_plugin_fixture(tmp.path(), ODIN3_NPU_POWER, "0.1.1", false, "export default 1;");
        assert_eq!(check_live_not_npu_locked(tmp.path()), Err(StageError::ReadOnlyLocked));
    }

    #[test]
    fn npu_lock_covers_token_variants_and_blocks_odin3_011_everywhere() {
        for locked in [
            "Odin3 NPU Power",
            "odin3 npu power",
            "ODIN3-NPU-POWER",
            "Odin3_NPU_Power",
            "Odin3  NPU  Power",
            "Odin3NPUPower",
            "npu",
            "NPU",
            "Npu",
            "iNpu",
            "Power.NPU",
            "set_npu_power_mode",
            "setNPUClock",
            "GPUNpuMode",
        ] {
            assert!(is_npu_locked(locked), "expected NPU lock for {locked:?}");
        }
        for allowed in [
            "InputPlumber",
            "unpublish",
            "runPublic",
            "input",
            "inputs",
            "set_input_mode",
            "PowerTools",
        ] {
            assert!(!is_npu_locked(allowed), "expected ordinary name for {allowed:?}");
        }

        let (tmp, lifecycle) = setup_homebrew();
        let npu_src = tmp.path().join("src-npu-011");
        write_plugin_fixture(&npu_src, ODIN3_NPU_POWER, "0.1.1", false, "export default 'locked';");
        assert_eq!(
            compute_package_digest(&npu_src).err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle
                .preview_install(&npu_src, "power-slot", &"a".repeat(64))
                .err(),
            Some(StageError::ReadOnlyLocked)
        );

        let live_npu = tmp.path().join("plugins/power-slot");
        write_plugin_fixture(&live_npu, ODIN3_NPU_POWER, "0.1.1", false, "export default 'locked';");
        let normal_src = tmp.path().join("src-normal");
        write_plugin_fixture(&normal_src, "PowerTools", "9.9.9", false, "export default 'new';");
        let normal_digest = compute_package_digest(&normal_src).unwrap();
        assert_eq!(
            lifecycle
                .preview_upgrade(&normal_src, "power-slot", &normal_digest)
                .err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle
                .preview_upgrade(&normal_src, "odin3-npu-power", &normal_digest)
                .err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle.preview_rollback(ODIN3_NPU_POWER).err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle.preview_rollback(" odin3 npu power ").err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            fs::read_to_string(live_npu.join("dist/index.js")).unwrap(),
            "export default 'locked';"
        );
    }

    #[test]
    fn tampered_state_rejects_unsafe_or_inconsistent_records() {
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        let sha_c = "c".repeat(64);

        // Two plugin records may not share a live directory path.
        let mut state = StagingState::empty();
        state.plugins.insert(
            "Alpha".to_owned(),
            fixture_record("Alpha", "shared-dir", &sha_a, None),
        );
        state.plugins.insert(
            "Beta".to_owned(),
            fixture_record("Beta", "shared-dir", &sha_b, None),
        );
        assert_state_load_error(state, StageError::StateCorrupt);

        // Two backup records may not share the same backup directory id.
        let backup = |name: &str, sha: &str| BackupRecord {
            backup_id: "bak-shared".to_owned(),
            dir_name: "dir-a".to_owned(),
            identity: fixture_identity(name, "0.9.0", sha),
            created_unix_secs: 1,
        };
        let mut state = StagingState::empty();
        let mut alpha = fixture_record("Alpha", "dir-a", &sha_a, Some(backup("Alpha", &sha_b)));
        alpha.grant_epoch = 2;
        state.plugins.insert("Alpha".to_owned(), alpha);
        let mut beta = fixture_record("Beta", "dir-b", &sha_b, Some(backup("Beta", &sha_c)));
        beta.backup.as_mut().unwrap().dir_name = "dir-b".to_owned();
        state.plugins.insert("Beta".to_owned(), beta);
        assert_state_load_error(state, StageError::StateCorrupt);

        // Cleared owner epochs cannot exceed the current grant epoch.
        let mut state = StagingState::empty();
        let mut record = fixture_record("Alpha", "dir-a", &sha_a, None);
        record.cleared_owner_epochs.insert(sha_b.clone(), 2);
        state.plugins.insert("Alpha".to_owned(), record);
        assert_state_load_error(state, StageError::StateCorrupt);

        // A saturated grant epoch could freeze future revocations.
        let mut state = StagingState::empty();
        let mut record = fixture_record("Alpha", "dir-a", &sha_a, None);
        record.grant_epoch = u64::MAX;
        state.plugins.insert("Alpha".to_owned(), record);
        assert_state_load_error(state, StageError::StateCorrupt);

        // Backup identity must differ from active identity and never inherit NPU names.
        let same = fixture_record("Alpha", "dir-a", &sha_a, None);
        let mut state = StagingState::empty();
        let mut record = same.clone();
        record.backup = Some(BackupRecord {
            backup_id: "bak-1".to_owned(),
            dir_name: "dir-a".to_owned(),
            identity: same.active.clone(),
            created_unix_secs: 1,
        });
        state.plugins.insert("Alpha".to_owned(), record);
        assert_state_load_error(state, StageError::StateCorrupt);

        let mut state = StagingState::empty();
        let mut record = fixture_record("Alpha", "dir-a", &sha_a, None);
        record.backup = Some(BackupRecord {
            backup_id: "odin3-npu-power".to_owned(),
            dir_name: "dir-a".to_owned(),
            identity: fixture_identity("Alpha", "0.9.0", &sha_b),
            created_unix_secs: 1,
        });
        state.plugins.insert("Alpha".to_owned(), record);
        assert_state_load_error(state, StageError::ReadOnlyLocked);
    }

    #[test]
    fn reviewed_generation_and_grant_readback_are_independent_receipts() {
        #[derive(Default)] struct Receipt { remaining: std::cell::Cell<bool>, deny_readback: std::cell::Cell<bool>, calls: std::cell::Cell<usize> }
        impl GrantStore for Receipt {
            fn list(&self, owner: u64) -> Option<Vec<grants::Entry>> {
                assert_eq!(owner, 41);
                if self.calls.get() > 0 && self.deny_readback.get() { return None; }
                let e = |name: &str, id: &str| grants::Entry { name:name.into(), id:id.into(), version:"1".into(), method:"fixture".into(), root:false };
                let mut rows = vec![e("Sibling", "other")];
                if self.calls.get() == 0 || self.remaining.get() { rows.push(e("Sample", "selected")); }
                Some(rows)
            }
            fn revoke_outcome(&self, owner: u64, id: &str) -> grants::RevokeOutcome {
                assert_eq!((owner,id), (41,"selected"));
                self.calls.set(self.calls.get()+1);
                grants::RevokeOutcome::Removed
            }
        }
        assert_eq!(next_review_generations(None, None).unwrap(), (1,1));
        assert!(matches!(next_review_generations(None, Some(1)), Err(StageError::PreconditionChanged)));
        for (remaining, no_read, complete) in [(false,false,true),(true,false,false),(false,true,false)] {
            let s = Receipt::default(); s.remaining.set(remaining); s.deny_readback.set(no_read);
            let actual = invalidate_plugin_grants(41,"Sample",&s);
            assert_eq!(actual, if complete { GrantInvalidation::Cleared { revoked:1 } }
                else { GrantInvalidation::Incomplete { revoked:1, failed:1 } });
            assert_eq!(s.calls.get(), 1);
        }
    }

    #[test]
    fn delayed_upgrade_review_does_not_replace_a_newer_lifecycle_even_if_original_bytes_return() {
        let (dir, lifecycle) = setup_homebrew();
        let grants = MockGrantStore::new();
        let v1 = dir.path().join("sample-v1");
        let v2 = dir.path().join("sample-v2");
        write_plugin_fixture(&v1,"Sample","1",false,"first");
        write_plugin_fixture(&v2,"Sample","2",false,"next");
        let first = compute_package_digest(&v1).unwrap();
        let next = compute_package_digest(&v2).unwrap();
        lifecycle.preview_install(&v1,"sample",&first).unwrap().commit_with_grants(Some(41),&grants).unwrap();
        let delayed = lifecycle.preview_upgrade(&v2,"sample",&next).unwrap();
        let finished = lifecycle.preview_upgrade(&v2,"sample",&next).unwrap().commit_with_grants(Some(41),&grants).unwrap();
        lifecycle.preview_failed_upgrade(&finished).unwrap().commit_with_grants(Some(41),&grants).unwrap();
        assert!(matches!(delayed.commit_with_grants(Some(41),&grants),Err(StageError::PreconditionChanged)));
        assert_eq!(compute_package_digest(&lifecycle.plugins_root.join("sample")).unwrap(), first);
        assert_eq!(fs::read_dir(lifecycle.staging_root.join(WORK_DIR)).unwrap().count(),0);
    }

    #[test]
    fn w42b_disk_receipt_rejects_stale_transition_or_grant_epoch_before_rename() {
        let (dir, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let old = dir.path().join("v1");
        let new = dir.path().join("v2");
        write_plugin_fixture(&old, "Sample", "1", false, "old");
        write_plugin_fixture(&new, "Sample", "2", false, "new");
        let d1 = compute_package_digest(&old).unwrap();
        let d2 = compute_package_digest(&new).unwrap();
        lifecycle.preview_install(&old, "sample", &d1).unwrap()
            .commit_with_grants(Some(41), &store).unwrap();
        let (failed, generation) = lifecycle.preview_upgrade(&new, "sample", &d2).unwrap()
            .commit_bound(Some(41), &store, None).unwrap();
        for wrong in [
            DiskGeneration { transition: generation.transition - 1, ..generation },
            DiskGeneration { grant_epoch: generation.grant_epoch - 1, ..generation },
        ] {
            let plan = lifecycle.preview_failed_upgrade(&failed).unwrap();
            assert!(matches!(plan.commit_bound(Some(41), &store, Some(wrong)),
                Err(StageError::PreconditionChanged)));
            assert_eq!(compute_package_digest(&lifecycle.plugins_root.join("sample")).unwrap(), d2);
        }
        let (rollback, _) = lifecycle.preview_failed_upgrade(&failed).unwrap()
            .commit_bound(Some(41), &store, Some(generation)).unwrap();
        assert_eq!(rollback.disk_recovery(&failed), DiskRecovery::Restored);
        assert_eq!(compute_package_digest(&lifecycle.plugins_root.join("sample")).unwrap(), d1);
        assert!(lifecycle.preview_failed_upgrade(&failed).is_err());
    }

    #[test]
    fn failed_upgrade_restores_only_its_own_generation_and_plugin() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let stage = |version: &str, first: bool| {
            let source = tmp.path().join(version);
            write_plugin_fixture(&source, "Alpha", version, false, version);
            let digest = compute_package_digest(&source).unwrap();
            let plan = if first {
                lifecycle.preview_install(&source, "alpha", &digest)
            } else {
                lifecycle.preview_upgrade(&source, "alpha", &digest)
            };
            plan.unwrap().commit_with_grants(Some(7), &store).unwrap()
        };
        let sibling = tmp.path().join("plugins/beta");
        write_plugin_fixture(&sibling, "Beta", "1.0.0", false, "sibling");
        let sibling_digest = compute_package_digest(&sibling).unwrap();
        let original = stage("1.0.0", true);
        let first = stage("2.0.0", false);
        let newest = stage("3.0.0", false);
        assert!(lifecycle.preview_failed_upgrade(&original).is_err());
        assert!(lifecycle.preview_failed_upgrade(&first).is_err());
        let restored = lifecycle.preview_failed_upgrade(&newest).unwrap()
            .commit_with_grants(Some(7), &store).unwrap();
        assert_eq!(restored.active, first.active);
        assert_eq!(compute_package_digest(&tmp.path().join("plugins/alpha")).unwrap(), first.active.sha256);
        assert_eq!(compute_package_digest(&sibling).unwrap(), sibling_digest);
        assert!(lifecycle.preview_failed_upgrade(&newest).is_err());
    }

    #[test]
    fn partial_copy_and_post_exchange_verification_restore_only_this_candidate() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let a = tmp.path().join("source-one");
        let b = tmp.path().join("source-two");
        let sibling = lifecycle.plugins_root.join("sibling");
        write_plugin_fixture(&a, "SyntheticTarget", "1", false, "one");
        write_plugin_fixture(&b, "SyntheticTarget", "2", false, "two");
        write_plugin_fixture(&sibling, "SyntheticSibling", "1", false, "never change");
        let old = compute_package_digest(&a).unwrap();
        let new = compute_package_digest(&b).unwrap();
        let unrelated = compute_package_digest(&sibling).unwrap();
        lifecycle.preview_install(&a, "target", &old).unwrap().commit_with_grants(Some(41), &store).unwrap();
        let state = fs::read(lifecycle.staging_root.join(STATE_FILE)).unwrap();
        let work = lifecycle.staging_root.join(WORK_DIR);
        let backups = lifecycle.staging_root.join(BACKUPS_DIR);
        let live = lifecycle.plugins_root.join("target");
        let intact = || {
            assert_eq!(compute_package_digest(&live).unwrap(), old);
            assert_eq!(compute_package_digest(&sibling).unwrap(), unrelated);
            assert_eq!(fs::read(lifecycle.staging_root.join(STATE_FILE)).unwrap(), state);
            assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
        };
        FAIL_PARTIAL_COPY.with(|flag| flag.set(true));
        assert!(matches!(lifecycle.preview_upgrade(&b, "target", &new), Err(StageError::Io(_))));
        assert!(!FAIL_PARTIAL_COPY.with(|flag| flag.replace(false)));
        intact();
        let plan = lifecycle.preview_upgrade(&b, "target", &new).unwrap();
        FAIL_PUBLISHED_VERIFY.with(|flag| flag.set(true));
        assert!(matches!(plan.commit_with_grants(Some(41), &store), Err(StageError::DigestMismatch)));
        assert!(!FAIL_PUBLISHED_VERIFY.with(|flag| flag.replace(false)));
        intact();
        // Exclusive allocation failure is not ownership: never clean a pre-existing slot.
        let collision = work.join("owned-by-sibling");
        fs::create_dir(&collision).unwrap();
        fs::write(collision.join("receipt"), b"unrelated").unwrap();
        assert!(stage_verified_tree(&b, &collision, &inspect_package_dir(&b).unwrap()).is_err());
        assert_eq!(fs::read(collision.join("receipt")).unwrap(), b"unrelated");
    }

    #[test]
    fn interrupted_verification_and_state_io_keep_version_backup_siblings_and_work_atomic() {
        // Every path, including the protected-name sentinel, belongs to this
        // test's newly-created temporary homebrew tree, not an installed plugin.
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let home = tmp.path();
        let plugins = home.join("plugins");
        let stage = home.join(".aurora-stage");
        let live = plugins.join("vela");
        let sibling = plugins.join("sibling");
        let protected = plugins.join("odin3-npu-power");
        write_plugin_fixture(&sibling,"Unrelated sibling","3.0.0",false,"sibling fixture only");
        write_plugin_fixture(&protected,ODIN3_NPU_POWER,"0.1.1",false,"protected fixture only");
        let package = |version: &str| {
            let dir = home.join(format!("source-{version}"));
            write_plugin_fixture(&dir,"Vela",version,false,&format!("fixture contents {version}"));
            let digest = compute_package_digest(&dir).unwrap();
            (dir,digest)
        };
        let (old,old_digest) = package("0.25.0");
        lifecycle.preview_install(&old,"vela",&old_digest).unwrap().commit_with_grants(Some(7),&store).unwrap();
        let (current,current_digest) = package("0.25.1");
        let committed = lifecycle.preview_upgrade(&current,"vela",&current_digest).unwrap()
            .commit_with_grants(Some(7),&store).unwrap();
        let backup = committed.backup.unwrap();
        let backup_path = stage.join(BACKUPS_DIR).join(&backup.backup_id);
        assert_eq!(backup.identity.version,"0.25.0");
        assert_eq!(committed.active.version,"0.25.1");
        let entries = |dir: &Path| -> std::collections::BTreeSet<_> {
            fs::read_dir(dir).unwrap().map(|e|e.unwrap().file_name()).collect()
        };
        let files = |dir: &Path| ["plugin.json","package.json","dist/index.js"].map(|part|fs::read(dir.join(part)).unwrap());
        let original_state = fs::read(stage.join(STATE_FILE)).unwrap();
        let original_layout = (entries(&stage), entries(&stage.join(BACKUPS_DIR)), entries(&plugins));
        let original_content = (files(&live),files(&backup_path),files(&sibling),files(&protected));
        let (next,next_digest) = package("0.25.2");
        let verify_restored = |discarded: &Path| {
            assert!(!discarded.exists());
            assert!(entries(&stage.join(WORK_DIR)).is_empty());
            assert_eq!((entries(&stage),entries(&stage.join(BACKUPS_DIR)),entries(&plugins)),original_layout);
            assert_eq!(fs::read(stage.join(STATE_FILE)).unwrap(),original_state);
            let state = lifecycle.load_state().unwrap();
            let record = &state.plugins["Vela"];
            assert_eq!(record.active.version,"0.25.1");
            assert_eq!(record.active.sha256,current_digest);
            assert_eq!(record.backup.as_ref().unwrap().backup_id,backup.backup_id);
            assert_eq!(compute_package_digest(&live).unwrap(),current_digest);
            assert_eq!(compute_package_digest(&backup_path).unwrap(),old_digest);
            assert_eq!((files(&live),files(&backup_path),files(&sibling),files(&protected)),original_content);
            assert!(!state.plugins.contains_key(ODIN3_NPU_POWER));
        };

        // The copied candidate is corrupted after preview. Commit-time tree
        // verification must reject it, even though the original source is valid.
        let plan = lifecycle.preview_upgrade(&next,"vela",&next_digest).unwrap();
        let copy = plan.staged_dir.clone().unwrap();
        fs::write(copy.join("dist/index.js"),b"incomplete synthetic copy").unwrap();
        assert!(matches!(plan.commit_with_grants(Some(7),&store),Err(StageError::DigestMismatch)));
        verify_restored(&copy);

        // A genuine temp file now exists when state persistence returns an
        // injected I/O error after the directory swap. Both must be unwound.
        let plan = lifecycle.preview_upgrade(&next,"vela",&next_digest).unwrap();
        let copy = plan.staged_dir.clone().unwrap();
        FAIL_WRITTEN_STATE_SYNC.with(|flag| flag.set(true));
        assert!(matches!(plan.commit_with_grants(Some(7),&store),Err(StageError::Io(_))));
        assert!(!FAIL_WRITTEN_STATE_SYNC.with(|flag| flag.replace(false)));
        verify_restored(&copy);
    }

    #[test]
    fn state_save_failure_compensates_install_upgrade_and_rollback() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        let src_v1 = tmp.path().join("src-v1");
        write_plugin_fixture(&src_v1, "PowerTools", "1.0.0", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        let install_plan = lifecycle
            .preview_install(&src_v1, "powertools", &digest_v1)
            .unwrap();
        arm_save_failure();
        assert!(matches!(
            install_plan.commit_with_grants(Some(7), &store),
            Err(StageError::Io(_))
        ));
        assert!(!tmp.path().join("plugins/powertools").exists());
        assert!(lifecycle.load_state().unwrap().plugins.is_empty());

        lifecycle
            .preview_install(&src_v1, "powertools", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(7), &store)
            .unwrap();

        let src_v2 = tmp.path().join("src-v2");
        write_plugin_fixture(&src_v2, "PowerTools", "2.0.0", false, "export default 'v2';");
        let digest_v2 = compute_package_digest(&src_v2).unwrap();
        let upgrade_plan = lifecycle
            .preview_upgrade(&src_v2, "powertools", &digest_v2)
            .unwrap();
        arm_save_failure();
        assert!(matches!(
            upgrade_plan.commit_with_grants(Some(7), &store),
            Err(StageError::Io(_))
        ));
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v1';"
        );
        let state = lifecycle.load_state().unwrap();
        let record = state.plugins.get("PowerTools").unwrap();
        assert_eq!(record.active.version, "1.0.0");
        assert_eq!(record.active.sha256, digest_v1);
        assert!(record.backup.is_none());
        assert_eq!(record.transition_count, 1);
        let backups_dir = tmp.path().join(".aurora-stage").join(BACKUPS_DIR);
        assert_eq!(fs::read_dir(&backups_dir).unwrap().count(), 0);
        assert_eq!(
            lifecycle.preview_rollback("PowerTools").err(),
            Some(StageError::NoRollbackBackup)
        );

        let upgraded = lifecycle
            .preview_upgrade(&src_v2, "powertools", &digest_v2)
            .unwrap()
            .commit_with_grants(Some(7), &store)
            .unwrap();
        let backup_id = upgraded.backup.unwrap().backup_id;
        let backup_dir = backups_dir.join(&backup_id);

        let rollback_plan = lifecycle.preview_rollback("PowerTools").unwrap();
        arm_save_failure();
        assert!(matches!(
            rollback_plan.commit_with_grants(Some(7), &store),
            Err(StageError::Io(_))
        ));
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v2';"
        );
        let state = lifecycle.load_state().unwrap();
        let record = state.plugins.get("PowerTools").unwrap();
        assert_eq!(record.active.version, "2.0.0");
        let backup = record.backup.as_ref().unwrap();
        assert_eq!(backup.backup_id, backup_id);
        assert_eq!(backup.identity.version, "1.0.0");
        assert_eq!(
            fs::read_to_string(backup_dir.join("dist/index.js")).unwrap(),
            "export default 'v1';"
        );

        let rolled = lifecycle
            .preview_rollback("PowerTools")
            .unwrap()
            .commit_with_grants(Some(7), &store)
            .unwrap();
        assert_eq!(rolled.active.version, "1.0.0");
        assert!(rolled.backup.is_none());
        assert!(!backup_dir.exists());
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/powertools/dist/index.js")).unwrap(),
            "export default 'v1';"
        );
        assert_eq!(
            fs::read_dir(tmp.path().join(".aurora-stage").join(WORK_DIR))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn ownerless_changes_defer_grant_revocation_until_reconcile() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        let src = tmp.path().join("src");
        write_plugin_fixture(&src, "PowerTools", "1.0.0", false, "export default 'v1';");
        let digest = compute_package_digest(&src).unwrap();
        store.insert(31, "PowerTools", "0.9.0", "set_tdp", &"a".repeat(64));
        store.insert(47, "PowerTools", "0.9.0", "set_tdp", &"b".repeat(64));
        store.insert(31, "Other", "1.0.0", "apply", &"c".repeat(64));

        let outcome = lifecycle
            .preview_install(&src, "powertools", &digest)
            .unwrap()
            .commit_with_grants(None, &store)
            .unwrap();
        assert_eq!(outcome.grants, GrantInvalidation::DeferredNoOwner);
        assert_eq!(store.count_for(31, "PowerTools"), 1);
        assert_eq!(store.count_for(47, "PowerTools"), 1);
        let state = lifecycle.load_state().unwrap();
        let record = state.plugins.get("PowerTools").unwrap();
        assert!(record.pending_grant_invalidation);
        assert!(record.cleared_owner_epochs.is_empty());

        assert_eq!(
            lifecycle.reconcile_pending_grants(0, &store).unwrap(),
            GrantInvalidation::DeferredNoOwner
        );
        assert_eq!(
            lifecycle.reconcile_pending_grants(31, &store).unwrap(),
            GrantInvalidation::Cleared { revoked: 1 }
        );
        assert_eq!(store.count_for(31, "PowerTools"), 0);
        assert_eq!(store.count_for(31, "Other"), 1);
        assert_eq!(store.count_for(47, "PowerTools"), 1);
        let state = lifecycle.load_state().unwrap();
        let record = state.plugins.get("PowerTools").unwrap();
        assert!(!record.pending_grant_invalidation);
        assert_eq!(
            record.cleared_owner_epochs.get(&owner_tag(31)).copied(),
            Some(record.grant_epoch)
        );

        // A second owner is still cleaned on its next reconcile via epoch mismatch.
        assert_eq!(
            lifecycle.reconcile_pending_grants(47, &store).unwrap(),
            GrantInvalidation::Cleared { revoked: 1 }
        );
        assert_eq!(store.count_for(47, "PowerTools"), 0);
        assert_eq!(
            lifecycle.reconcile_pending_grants(47, &store).unwrap(),
            GrantInvalidation::NotRequired
        );

        // Reconciling a fresh homebrew root never creates staging directories.
        let absent = tempfile::tempdir().unwrap();
        fs::create_dir_all(absent.path().join("plugins")).unwrap();
        let absent_lifecycle = PluginLifecycle::for_homebrew(absent.path());
        assert_eq!(
            absent_lifecycle.reconcile_pending_grants(31, &store).unwrap(),
            GrantInvalidation::NotRequired
        );
        assert!(!absent.path().join(".aurora-stage").exists());
    }

    #[test]
    fn atomic_uninstall_removes_plugin_revokes_grants_restores_on_save_failure_and_blocks_npu() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let owner = 76561198000000099u64;

        let src_v1 = tmp.path().join("src-uninstall-v1");
        write_plugin_fixture(&src_v1, "DeckyDemo", "1.0.0", false, "export default 1;");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        lifecycle
            .preview_install(&src_v1, "deckydemo", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(owner), &store)
            .unwrap();

        store.insert(owner, "DeckyDemo", "1.0.0", "run", &"1".repeat(64));
        store.insert(owner, "OtherPlugin", "1.0.0", "run", &"2".repeat(64));

        // Compensating rollback restores live dir if state persistence fails.
        let plan_fail = lifecycle.preview_uninstall("DeckyDemo").unwrap();
        assert_eq!(plan_fail.preview().operation, Operation::Uninstall);
        assert!(plan_fail.preview().will_invalidate_grants);
        arm_save_failure();
        assert!(plan_fail.commit_with_grants(Some(owner), &store).is_err());
        assert!(tmp.path().join("plugins/deckydemo/dist/index.js").exists());

        // Successful uninstall removes plugin directory, state record, and only its grants.
        let plan_ok = lifecycle.preview_uninstall("DeckyDemo").unwrap();
        let outcome = plan_ok.commit_with_grants(Some(owner), &store).unwrap();
        assert_eq!(outcome.operation, Operation::Uninstall);
        assert_eq!(outcome.plugin_name, "DeckyDemo");
        assert_eq!(outcome.dir_name, "deckydemo");
        assert_eq!(store.count_for(owner, "DeckyDemo"), 0);
        assert_eq!(store.count_for(owner, "OtherPlugin"), 1);
        assert!(!tmp.path().join("plugins/deckydemo").exists());
        assert!(!lifecycle.load_state().unwrap().plugins.contains_key("DeckyDemo"));

        // Odin3 NPU Power is unconditionally refused for uninstall.
        let npu_live = tmp.path().join("plugins/odin3-npu-power");
        write_plugin_fixture(&npu_live, ODIN3_NPU_POWER, "0.1.1", false, "export default 0;");
        assert_eq!(
            lifecycle.preview_uninstall(ODIN3_NPU_POWER).err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle.find_plugin_dir(ODIN3_NPU_POWER).err(),
            Some(StageError::ReadOnlyLocked)
        );
        assert!(npu_live.join("dist/index.js").exists());
    }

    fn build_zip_with_python(zip_path: &Path, script: &str) {
        let status = std::process::Command::new("python3")
            .arg("-I")
            .arg("-B")
            .arg("-c")
            .arg(script)
            .arg(zip_path)
            .status()
            .expect("python3 must be available to build test zip");
        assert!(status.success(), "python3 test zip builder failed");
    }

    #[test]
    fn safe_zip_extraction_installs_upgrades_and_rejects_zip_slip_symlinks_and_npu() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();

        // 1. Valid v1 ZIP installs cleanly.
        let zip_v1 = tmp.path().join("demo-v1.zip");
        build_zip_with_python(
            &zip_v1,
            r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("demo-zip/plugin.json", '{"name":"ZipDemo","api_version":2,"author":"QA","flags":[]}')
    zf.writestr("demo-zip/package.json", '{"version":"1.0.0"}')
    zf.writestr("demo-zip/dist/index.js", 'export default "v1";')
"#,
        );
        let install_plan = lifecycle.preview_install_zip(&zip_v1).unwrap();
        assert_eq!(install_plan.preview().operation, Operation::Install);
        assert_eq!(install_plan.preview().plugin_name, "ZipDemo");
        let installed = install_plan.commit_with_grants(Some(5), &store).unwrap();
        assert_eq!(installed.dir_name, "demo-zip");
        assert_eq!(
            fs::read_to_string(tmp.path().join("plugins/demo-zip/dist/index.js")).unwrap(),
            "export default \"v1\";"
        );

        // 2. Valid v2 ZIP upgrades atomically and preserves v1 backup.
        let zip_v2 = tmp.path().join("demo-v2.zip");
        build_zip_with_python(
            &zip_v2,
            r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("demo-zip/plugin.json", '{"name":"ZipDemo","api_version":2,"author":"QA","flags":[]}')
    zf.writestr("demo-zip/package.json", '{"version":"2.0.0"}')
    zf.writestr("demo-zip/dist/index.js", 'export default "v2";')
"#,
        );
        let upgrade_plan = lifecycle.preview_upgrade_zip(&zip_v2, "demo-zip").unwrap();
        assert_eq!(upgrade_plan.preview().operation, Operation::Upgrade);
        assert_eq!(upgrade_plan.preview().target.version, "2.0.0");
        let upgraded = upgrade_plan.commit_with_grants(Some(5), &store).unwrap();
        assert!(upgraded.backup.is_some());

        // 3. Zip-slip traversal (`../escape.txt`) is rejected fail-closed.
        let zip_slip = tmp.path().join("slip.zip");
        build_zip_with_python(
            &zip_slip,
            r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("../escape.txt", "evil")
"#,
        );
        assert!(matches!(
            lifecycle.preview_install_zip(&zip_slip),
            Err(StageError::UnsafeFileType(_))
        ));

        // 4. Symlink entry inside ZIP is rejected fail-closed.
        let zip_symlink = tmp.path().join("symlink.zip");
        build_zip_with_python(
            &zip_symlink,
            r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    info = zipfile.ZipInfo("demo/leak.txt")
    info.create_system = 3
    info.external_attr = (0o120777 << 16)
    zf.writestr(info, "/etc/passwd")
"#,
        );
        assert!(matches!(
            lifecycle.preview_install_zip(&zip_symlink),
            Err(StageError::UnsafeFileType(_))
        ));

        // 5. ZIP containing Odin3 NPU Power is unconditionally refused.
        let zip_npu = tmp.path().join("npu.zip");
        build_zip_with_python(
            &zip_npu,
            r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("safe/plugin.json", '{"name":"Odin3 NPU Power","api_version":1,"flags":[]}')
    zf.writestr("safe/package.json", '{"version":"0.2.0"}')
    zf.writestr("safe/dist/index.js", 'export default 0;')
"#,
        );
        assert_eq!(
            lifecycle.preview_install_zip(&zip_npu).err(),
            Some(StageError::ReadOnlyLocked)
        );
    }

    fn synthetic_store_entry(name: &str, version: &str, source: &str) -> StorePluginEntry {
        StorePluginEntry {
            name: name.into(),
            author: source.into(),
            description: String::new(),
            tags: Vec::new(),
            version: version.into(),
            download_url: format!("https://example.invalid/{source}/{version}.zip"),
        }
    }

    #[test]
    fn m46a_store_refresh_does_not_promote_incomparable_previous_version() {
        let installed = [("Synthetic Themes".into(), "nightly-2026.02".into())];
        let previous = [synthetic_store_entry("Synthetic Themes", "nightly-2026.01", "source-a")];
        assert!(super::super::store_update_candidates(&installed, &previous).is_empty());
    }

    #[test]
    fn m46a_store_prerelease_precedence_survives_refresh() {
        let installed = [("Synthetic Themes".into(), "2.1.0-rc.2".into())];
        let rc = synthetic_store_entry("Synthetic Themes", "2.1.0-rc.10", "source-a");
        let stable = synthetic_store_entry("Synthetic Themes", "v2.1+release.2", "source-a");
        for entry in [rc, stable] {
            let updates = super::super::store_update_candidates(&installed, std::slice::from_ref(&entry));
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].available, entry);
        }
    }

    #[test]
    fn m46a_store_rollback_build_metadata_and_invalid_labels_are_not_updates() {
        for (installed, offered) in [
            ("2.1.0", "2.1.0-rc.2"),
            ("2.1.0-rc.10", "2.1.0-rc.2"),
            ("2.1.0+new", "v2.1+old"),
            ("2.1.0", "2.2.0-"),
            ("2.1.0", "2.2.0+bad+tag"),
            ("2.1.0", "2.2.0-rc.02"),
        ] {
            let local = [("Synthetic Themes".into(), installed.into())];
            let entry = synthetic_store_entry("Synthetic Themes", offered, "source-a");
            assert!(super::super::store_update_candidates(&local, &[entry]).is_empty(),
                "{offered} must not be presented as newer than {installed}");
        }
    }

    #[test]
    fn m46a_store_duplicate_sources_reorder_and_loss_do_not_substitute_updates() {
        let installed = [("Synthetic Themes".into(), "2.1.0".into())];
        let a = synthetic_store_entry("Synthetic Themes", "2.2.0", "source-a");
        let old = synthetic_store_entry("synthetic themes", "2.0.0", "source-b");
        for catalog in [vec![a.clone(), old.clone()], vec![old.clone(), a.clone()], vec![old], vec![]] {
            assert!(super::super::store_update_candidates(&installed, &catalog).is_empty());
        }
        let restored = super::super::store_update_candidates(&installed, std::slice::from_ref(&a));
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].available, a);
    }

    #[test]
    fn m46a_store_standard_update_retains_lock_and_installed_identity() {
        let installed = [("Synthetic Themes".into(), "2.1".into()), ("Odin3 NPU Power".into(), "0.1.1".into())];
        // Store upgrades must match the installed manifest name exactly.
        let update = synthetic_store_entry("Synthetic Themes", "v2.1.1", "source-a");
        let protected = synthetic_store_entry("Odin3 NPU Power", "9.0.0", "source-a");
        assert!(super::super::store_update_candidates(
            &installed, std::slice::from_ref(&protected),
        ).is_empty());
        let updates = super::super::store_update_candidates(&installed, &[protected, update.clone()]);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].plugin_name, "Synthetic Themes");
        assert_eq!(updates[0].installed_version, "2.1");
        assert_eq!(updates[0].available, update);
    }

    #[test]
    fn m50t_store_update_rejects_case_only_alias_and_ambiguous_artifact_sources() {
        let installed = [("Synthetic Themes".into(), "2.1".into())];
        let alias = synthetic_store_entry("synthetic themes", "v2.1.1", "source-a");
        assert!(super::super::store_update_candidates(&installed, &[alias]).is_empty());

        let a = synthetic_store_entry("Synthetic Themes", "v2.1.1", "source-a");
        let b = synthetic_store_entry("Synthetic Themes", "v2.1.1", "source-b");
        let updates = super::super::store_update_candidates(&installed, std::slice::from_ref(&a));
        assert_eq!(updates.len(), 1);
        assert!(super::super::store_update(&updates, &a).is_some());
        assert!(super::super::store_update(&updates, &b).is_none());
        for entries in [[a.clone(), b.clone()], [b, a]] {
            assert!(super::super::store_update_candidates(&installed, &entries).is_empty());
        }
    }

    #[test]
    fn store_zip_url_and_catalog_filter_validate_https_and_exclude_npu() {
        assert!(validate_store_zip_url("https://plugins.deckbrew.xyz/plugins/123.zip").is_ok());
        assert!(validate_store_zip_url("https://cdn.tzatzikiweeb.moe/file/steam-deck-homebrew/versions/abcd.zip").is_ok());
        assert!(validate_store_zip_url("https://example.org/releases/plugin.zip").is_ok());
        assert!(validate_store_zip_url("http://plugins.deckbrew.xyz/a.zip").is_err());
        assert!(validate_store_zip_url("https://127.0.0.1/a.zip").is_err());
        assert!(validate_store_zip_url("https://localhost/a.zip").is_err());
        assert!(validate_store_zip_url("https://user:pass@plugins.deckbrew.xyz/a.zip").is_err());
        assert_eq!(
            validate_store_zip_url("https://example.org/run/vela-npu/power/a.zip"),
            Err(StageError::ReadOnlyLocked)
        );

        let catalog_json = br#"[
            {"name":"Odin3 NPU Power","author":"Locked","description":"NPU","versions":[{"name":"0.2.0","hash":"aaaa1111"}]},
            {"name":"CSS Loader","author":"DeckThemes","description":"Customize Steam UI themes","tags":["UI","Themes"],"versions":[{"name":"2.1.0","hash":"bbbb2222"}]},
            {"name":"SteamGridDB","author":"SteamGridDB","description":"Custom artwork","tags":["Artwork"],"versions":[{"name":"1.5.0","hash":"cccc3333"}]}
        ]"#;
        let parsed = parse_store_catalog_json(catalog_json).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "CSS Loader");
        assert_eq!(parsed[0].version, "2.1.0");
        assert_eq!(parsed[0].description, "Customize Steam UI themes");
        assert_eq!(parsed[0].tags, vec!["UI", "Themes"]);
        assert!(parsed[0].download_url.starts_with(DECKY_STORE_CDN_PREFIX));

        // 2 MiB catalog JSON cap enforced fail-closed.
        let oversized = vec![b' '; MAX_STORE_CATALOG_BYTES + 1];
        assert_eq!(
            parse_store_catalog_json(&oversized),
            Err(StageError::LimitExceeded("store catalog size"))
        );
        assert_eq!(MAX_STORE_CATALOG_BYTES, 2 * 1024 * 1024);
        assert_eq!(MAX_ZIP_BYTES, 32 * 1024 * 1024);

        // Bulk update checker flags outdated plugins, skips up-to-date ones, and never touches Odin3 NPU Power.
        let installed = vec![
            ("Odin3 NPU Power".to_owned(), "0.1.1".to_owned()),
            ("CSS Loader".to_owned(), "2.0.0".to_owned()),
            ("SteamGridDB".to_owned(), "1.5.0".to_owned()),
        ];
        let updates = compute_available_updates(&installed, &parsed);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].plugin_name, "CSS Loader");
        assert_eq!(updates[0].installed_version, "2.0.0");
        assert_eq!(updates[0].available.version, "2.1.0");
    }

    #[test]
    fn ssrf_and_redirect_policy_rejects_ipv6_obfuscated_private_and_excess_hops_while_allowing_public_cdns() {
        for bad in [
            "http://plugins.deckbrew.xyz/a.zip",
            "file:///etc/passwd.zip",
            "https://user:pass@github.com/org/repo/releases/download/v1/p.zip",
            "https://user@example.org/p.zip",
            "https://127.0.0.1/p.zip",
            "https://10.0.0.1/p.zip",
            "https://172.16.0.1/p.zip",
            "https://192.168.1.1/p.zip",
            "https://169.254.169.254/latest/meta-data/p.zip",
            "https://0.0.0.0/p.zip",
            "https://[::1]/p.zip",
            "https://[::1]:443/p.zip",
            "https://[::]/p.zip",
            "https://[fe80::1]/p.zip",
            "https://[fc00::1]/p.zip",
            "https://[fd12:3456:789a::1]/p.zip",
            "https://[::ffff:127.0.0.1]/p.zip",
            "https://[::ffff:10.0.0.1]/p.zip",
            "https://[::ffff:169.254.169.254]/p.zip",
            "https://[::ffff:192.168.1.1]/p.zip",
            "https://2130706433/p.zip",
            "https://0x7f000001/p.zip",
            "https://0x7f.0.0.1/p.zip",
            "https://0177.0.0.1/p.zip",
            "https://127.1/p.zip",
            "https://010.010.010.010/p.zip",
            "https://intranet/p.zip",
            "https://metadata/p.zip",
            "https://localhost/p.zip",
            "https://foo.localhost/p.zip",
            "https://printer.local/p.zip",
            "https://svc.internal/p.zip",
            "https://example.org",
        ] {
            assert!(
                validate_store_zip_url(bad).is_err(),
                "expected validate_store_zip_url to reject {bad}"
            );
        }
        assert_eq!(
            validate_store_zip_url("https://objects.githubusercontent.com/run/vela-npu/power/p.zip"),
            Err(StageError::ReadOnlyLocked)
        );

        // Public HTTPS CDN redirect hops (even without .zip suffix on signed URLs) succeed under hop cap.
        for good_hop in [
            "https://objects.githubusercontent.com/github-production-release-asset-123/456?X-Amz-Signature=deadbeef",
            "https://release-assets.githubusercontent.com/assets/signed-payload",
            "https://cdn.tzatzikiweeb.moe/file/steam-deck-homebrew/versions/abcd",
            "https://plugins.deckbrew.xyz/plugins",
        ] {
            let parsed = reqwest::Url::parse(good_hop).unwrap();
            assert!(
                validate_redirect_hop(0, &parsed).is_ok(),
                "expected redirect hop {good_hop} to be allowed"
            );
            assert!(
                validate_redirect_hop(4, &parsed).is_ok(),
                "expected 5th hop {good_hop} to be allowed"
            );
            assert_eq!(
                validate_redirect_hop(5, &parsed),
                Err("too many redirects"),
                "expected hop cap at 5 for {good_hop}"
            );
        }

        // Redirect hops to HTTP, loopback, RFC1918, link-local, ULA, IPv4-mapped IPv6, single-label, userinfo, or NPU fail closed.
        for bad_hop in [
            "http://objects.githubusercontent.com/assets/signed",
            "https://127.0.0.1/internal",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.5/secret",
            "https://172.16.1.2/secret",
            "https://192.168.0.1/secret",
            "https://[::1]/secret",
            "https://[::ffff:127.0.0.1]/secret",
            "https://[fe80::1]/secret",
            "https://[fc00::1]/secret",
            "https://[::]/secret",
            "https://intranet/secret",
            "https://box.local/secret",
            "https://user:pass@objects.githubusercontent.com/secret",
            "https://objects.githubusercontent.com/run/vela-npu/power/mode",
        ] {
            let parsed = reqwest::Url::parse(bad_hop).unwrap();
            assert!(
                validate_redirect_hop(1, &parsed).is_err(),
                "expected redirect hop {bad_hop} to be blocked"
            );
        }
    }

    #[test]
    fn safe_zip_extract_uses_fd_fchmod_and_preserves_exec_and_regular_modes() {
        assert!(SAFE_ZIP_EXTRACT_PY.contains("os.fchmod(dst.fileno(), mode)"));
        assert!(!SAFE_ZIP_EXTRACT_PY.contains("os.chmod("));

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("modes.zip");
        let extract_dir = tmp.path().join("out");
        fs::create_dir_all(&extract_dir).unwrap();
        build_zip_with_python(
            &zip_path,
            r##"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as zf:
    exe = zipfile.ZipInfo("demo/bin/helper.sh")
    exe.create_system = 3
    exe.external_attr = (0o100755 << 16)
    zf.writestr(exe, "#!/bin/sh\necho hi\n")
    reg = zipfile.ZipInfo("demo/data.txt")
    reg.create_system = 3
    reg.external_attr = (0o100644 << 16)
    zf.writestr(reg, "hello\n")
"##,
        );
        extract_zip_with_python(&zip_path, &extract_dir).unwrap();
        let exe_mode = fs::symlink_metadata(extract_dir.join("demo/bin/helper.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let reg_mode = fs::symlink_metadata(extract_dir.join("demo/data.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(exe_mode, 0o755);
        assert_eq!(reg_mode, 0o644);
    }

    #[test]
    fn is_public_ip_rejects_nat64_siit_special_ipv6_and_allows_public_addrs() {
        for bad in [
            "64:ff9b::127.0.0.1",
            "64:ff9b::10.0.0.1",
            "64:ff9b:1::1",
            "100::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:2::1",
            "2002:7f00:1::1",
            "::ffff:127.0.0.1",
        ] {
            let ip: std::net::IpAddr = bad.parse().unwrap();
            assert!(!is_public_ip(ip), "expected is_public_ip to reject {bad}");
        }

        // RFC 2765 SIIT / IPv4-translated prefix `::ffff:0:0:0/96` (`::ffff:0:127.0.0.1`).
        let siit_loopback =
            std::net::IpAddr::V6(std::net::Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0x7f00, 1));
        assert!(!is_public_ip(siit_loopback));
        let siit_public_tail =
            std::net::IpAddr::V6(std::net::Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0x0101, 0x0101));
        assert!(!is_public_ip(siit_public_tail));

        for good in ["1.1.1.1", "140.82.121.4", "2606:4700:4700::1111"] {
            let ip: std::net::IpAddr = good.parse().unwrap();
            assert!(is_public_ip(ip), "expected is_public_ip to accept {good}");
        }
    }

    #[test]
    fn validate_resolved_addrs_is_fail_closed_against_empty_and_private_dns_rebinding() {
        assert!(matches!(
            validate_resolved_addrs(&[]),
            Err(StageError::UnsafeFileType(_))
        ));

        let public_v4: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let public_v4_github: SocketAddr = "140.82.121.4:443".parse().unwrap();
        let public_v6: SocketAddr = "[2606:4700:4700::1111]:443".parse().unwrap();
        let loopback_v4: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let loopback_v6: SocketAddr = "[::1]:443".parse().unwrap();
        let nat64_loopback: SocketAddr = "[64:ff9b::7f00:1]:443".parse().unwrap();
        let siit_loopback = SocketAddr::new(
            std::net::IpAddr::V6(std::net::Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0x7f00, 1)),
            443,
        );

        assert!(matches!(
            validate_resolved_addrs(&[public_v4, loopback_v4]),
            Err(StageError::UnsafeFileType(_))
        ));
        assert!(matches!(
            validate_resolved_addrs(&[loopback_v6]),
            Err(StageError::UnsafeFileType(_))
        ));
        assert!(matches!(
            validate_resolved_addrs(&[nat64_loopback]),
            Err(StageError::UnsafeFileType(_))
        ));
        assert!(matches!(
            validate_resolved_addrs(&[public_v6, siit_loopback]),
            Err(StageError::UnsafeFileType(_))
        ));

        let all_public = vec![public_v4, public_v4_github, public_v6];
        assert_eq!(validate_resolved_addrs(&all_public), Ok(all_public));
    }

    #[test]
    fn canonical_verified_zip_roundtrips_with_python_and_exact_sha256() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

        let (tmp, lifecycle) = setup_homebrew();
        let src = tmp.path().join("src-iso-v1");
        write_plugin_fixture(&src, "AGY Vela Iso", "0.25.1-iso", false, "export default 'v1';");
        fs::write(src.join("main.py"), "class Plugin:\n    async def _main(self):\n        return None\n").unwrap();
        let expected = inspect_package_dir(&src).unwrap();

        let plan = lifecycle
            .preview_install(&src, "agy-test-vela-iso", &expected.sha256)
            .unwrap();
        let prepared = plan.prepare_loader_transaction().unwrap();
        let artifact = prepared.to_verified_loader_artifact().unwrap();
        assert!(artifact.artifact_uri.starts_with("file:///"));
        assert!(artifact.artifact_uri.contains("/.aurora-stage/work/"));
        assert!(artifact.artifact_uri.ends_with(".zip"));
        assert_eq!(artifact.tree_sha256, expected.sha256);

        let zip_path = PathBuf::from(artifact.artifact_uri.strip_prefix("file://").unwrap());
        let raw_bytes = fs::read(&zip_path).unwrap();
        assert_eq!(hex_lower(&Sha256::digest(&raw_bytes)), artifact.zip_sha256);
        assert_eq!(fs::symlink_metadata(&zip_path).unwrap().mode() & 0o777, 0o400);

        // Independently extract via Python zipfile (same engine as PluginLoader v3.3.1).
        let out_dir = tmp.path().join("extracted-check");
        fs::create_dir_all(&out_dir).unwrap();
        extract_zip_with_python(&zip_path, &out_dir).unwrap();
        let extracted_plugin = out_dir.join("agy-test-vela-iso");
        assert_eq!(inspect_package_dir(&extracted_plugin).unwrap(), expected);

        // Dropping an uncommitted PreparedLoaderTx removes its temporary ZIP.
        drop(prepared);
        assert!(!zip_path.exists());
    }

    #[test]
    fn prepared_loader_upgrade_preserves_backup_after_dispatch_and_cleans_on_pre_dispatch_drop() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let src_v1 = tmp.path().join("src-v1");
        write_plugin_fixture(&src_v1, "AGY Vela Iso", "0.25.1-iso", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        lifecycle
            .preview_install(&src_v1, "agy-test-vela-iso", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(7), &store)
            .unwrap();

        let src_v2 = tmp.path().join("src-v2");
        write_plugin_fixture(&src_v2, "AGY Vela Iso", "0.32.1-iso", false, "export default 'v2';");
        let digest_v2 = compute_package_digest(&src_v2).unwrap();

        // 1. Pre-dispatch drop removes temporary backup dir cleanly.
        let prep1 = lifecycle
            .preview_upgrade(&src_v2, "agy-test-vela-iso", &digest_v2)
            .unwrap()
            .prepare_loader_transaction()
            .unwrap();
        let backup1 = prep1.staged_backup.as_ref().unwrap().1.clone();
        assert!(backup1.exists());
        drop(prep1);
        assert!(!backup1.exists());

        // 2. Post-dispatch drop preserves verified v1 backup for recovery.
        let mut prep2 = lifecycle
            .preview_upgrade(&src_v2, "agy-test-vela-iso", &digest_v2)
            .unwrap()
            .prepare_loader_transaction()
            .unwrap();
        let backup2 = prep2.staged_backup.as_ref().unwrap().1.clone();
        prep2.mark_loader_dispatched();
        drop(prep2);
        assert!(backup2.exists());
        assert_eq!(compute_package_digest(&backup2).unwrap(), digest_v1);
    }

    #[test]
    fn preview_uninstall_and_rollback_reject_duplicate_plugin_name_with_state_record() {
        let (tmp, lifecycle) = setup_homebrew();
        let store = MockGrantStore::new();
        let owner = 76561198000000101u64;

        // Install v1 and upgrade to v2 so StagingState records both active state and a rollback backup.
        let src_v1 = tmp.path().join("src-dup-v1");
        write_plugin_fixture(&src_v1, "DupGuardDemo", "1.0.0", false, "export default 'v1';");
        let digest_v1 = compute_package_digest(&src_v1).unwrap();
        lifecycle
            .preview_install(&src_v1, "dupguard", &digest_v1)
            .unwrap()
            .commit_with_grants(Some(owner), &store)
            .unwrap();

        let src_v2 = tmp.path().join("src-dup-v2");
        write_plugin_fixture(&src_v2, "DupGuardDemo", "2.0.0", false, "export default 'v2';");
        let digest_v2 = compute_package_digest(&src_v2).unwrap();
        let upgraded = lifecycle
            .preview_upgrade(&src_v2, "dupguard", &digest_v2)
            .unwrap()
            .commit_with_grants(Some(owner), &store)
            .unwrap();
        assert!(upgraded.backup.is_some());
        assert!(lifecycle.load_state().unwrap().plugins.contains_key("DupGuardDemo"));

        // Introduce a sibling plugin directory declaring the same plugin.json name.
        let sibling_dup = tmp.path().join("plugins/dupguard-copy");
        write_plugin_fixture(
            &sibling_dup,
            "DupGuardDemo",
            "1.0.0",
            false,
            "export default 'dup';",
        );

        assert_eq!(
            lifecycle.preview_uninstall("DupGuardDemo").err(),
            Some(StageError::DuplicatePluginName)
        );
        assert_eq!(
            lifecycle.preview_rollback("DupGuardDemo").err(),
            Some(StageError::DuplicatePluginName)
        );

        let work_dir = tmp.path().join(".aurora-stage").join(WORK_DIR);
        assert_eq!(fs::read_dir(&work_dir).unwrap().count(), 0);

        // Removing the ambiguous sibling restores both read-only previews cleanly.
        fs::remove_dir_all(&sibling_dup).unwrap();
        let uninstall_plan = lifecycle.preview_uninstall("DupGuardDemo").unwrap();
        assert_eq!(uninstall_plan.preview().operation, Operation::Uninstall);
        assert_eq!(uninstall_plan.preview().dir_name, "dupguard");
        drop(uninstall_plan);

        let rollback_plan = lifecycle.preview_rollback("DupGuardDemo").unwrap();
        assert_eq!(rollback_plan.preview().operation, Operation::Rollback);
        assert_eq!(rollback_plan.preview().dir_name, "dupguard");
        assert_eq!(rollback_plan.preview().target.version, "1.0.0");
        drop(rollback_plan);
        assert_eq!(fs::read_dir(&work_dir).unwrap().count(), 0);
    }
}
