//! Fail-closed, cross-platform atomic plugin lifecycle transactions
//! (`P09b.06` staged install/update/migration + `P09b.08` verified rollback).
//!
//! Security & durability invariants:
//! - Staging work dirs, backups, and `state.json` live in a private
//!   `staging_root` strictly disjoint from `plugins_root`, so plugin scanners
//!   never observe partial trees.
//! - Every staged entry, source tree, live directory, and backup tree rejects
//!   path traversal (`..`, absolute paths, drive letters, backslashes, NUL),
//!   symlinks, Windows reparse points/junctions, hardlinks (`nlink != 1` on
//!   Unix), and oversized or deep trees.
//! - Decky `plugin.json`, `package.json`, and `dist/index.js` are strictly
//!   validated before any live mutation, and `Odin3 NPU Power` (or any
//!   NPU-targeting identifier) is permanently read-only locked.
//! - All directory updates use atomic sibling swap with compensating rollback:
//!   any failure during staging, copy, migration, swap, post-swap verification,
//!   or durable `state.json` persistence restores the exact pre-transaction
//!   bytes of both plugin and settings trees and leaves zero partial state in
//!   `staging_root/work/`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ODIN3_NPU_POWER: &str = "Odin3 NPU Power";
pub const STATE_FORMAT_VERSION: u32 = 1;
pub const TREE_DIGEST_DOMAIN: &[u8] = b"aurora.decky.stage.tree.v1\0";

const STATE_FILE: &str = "state.json";
const WORK_DIR: &str = "work";
const BACKUPS_DIR: &str = "backups";

const MAX_DIR_NAME_BYTES: usize = 128;
const MAX_STATE_BYTES: u64 = 512 * 1024;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STAGE_DEPTH: usize = 16;
const MAX_STAGE_DIRS: usize = 256;
const MAX_STAGE_FILES: usize = 1024;
const MAX_STAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FLAGS: usize = 32;
const MAX_PLUGINS_SCAN: usize = 512;

static TX_LOCK: Mutex<()> = Mutex::new(());
static TX_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
#[derive(Default)]
struct TestFaultState {
    fail_copy_after_files: Option<usize>,
    copied_files: usize,
    fail_rename_to_live: bool,
    fail_post_swap_verify: bool,
    fail_state_save: bool,
}

#[cfg(test)]
thread_local! {
    static TEST_FAULTS: std::cell::RefCell<TestFaultState> =
        std::cell::RefCell::new(TestFaultState::default());
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransactionError {
    #[error("plugin is permanently read-only locked")]
    ReadOnlyLocked,
    #[error("unsafe path traversal or invalid path: {0}")]
    PathTraversal(String),
    #[error("unsafe symlink, reparse point, or special file: {0}")]
    UnsafeFileType(String),
    #[error("invalid plugin manifest: {0}")]
    InvalidManifest(String),
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("interrupted copy during staging: {0}")]
    InterruptedCopy(String),
    #[error("safety limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("plugin already installed: {0}")]
    AlreadyInstalled(String),
    #[error("plugin not installed: {0}")]
    NotInstalled(String),
    #[error("plugin identity mismatch: expected '{expected}', found '{actual}'")]
    PluginIdentityMismatch { expected: String, actual: String },
    #[error("duplicate plugin name installed: {0}")]
    DuplicatePluginName(String),
    #[error("staged package is identical to installed version")]
    NoChange,
    #[error("no rollback backup available")]
    NoRollbackBackup,
    #[error("rollback backup directory is missing")]
    BackupMissing,
    #[error("staging state is corrupt: {0}")]
    StateCorrupt(String),
    #[error("precondition changed: {0}")]
    PreconditionChanged(String),
    #[error("settings migration failed: {0}")]
    MigrationFailed(String),
    #[error("transaction failed ({cause}) and rollback compensation failed ({recovery})")]
    RollbackFailed { cause: String, recovery: String },
    #[error("io error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionOp {
    Install,
    Update,
    Rollback,
    Uninstall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageIdentity {
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub root: bool,
    pub author: Option<String>,
    pub sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSnapshot {
    pub sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRecord {
    pub backup_id: String,
    pub dir_name: String,
    pub identity: PackageIdentity,
    #[serde(default)]
    pub settings: Option<SettingsSnapshot>,
    pub created_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginTransactionRecord {
    pub plugin_name: String,
    pub dir_name: String,
    pub active: PackageIdentity,
    pub backup: Option<BackupRecord>,
    pub transition_count: u64,
    pub grant_epoch: u64,
    pub updated_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionState {
    pub format: u32,
    pub plugins: BTreeMap<String, PluginTransactionRecord>,
}

impl TransactionState {
    pub fn empty() -> Self {
        Self {
            format: STATE_FORMAT_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionPreview {
    pub op: TransactionOp,
    pub plugin_name: String,
    pub dir_name: String,
    pub current: Option<PackageIdentity>,
    pub target: PackageIdentity,
    pub will_create_backup: bool,
    pub will_invalidate_grants: bool,
    pub requests_root: bool,
    pub root_escalated: bool,
}

impl TransactionPreview {
    pub fn touches_protected_package(&self) -> bool {
        is_npu_locked(&self.plugin_name)
            || is_npu_locked(&self.dir_name)
            || is_npu_locked(&self.target.name)
            || self
                .current
                .as_ref()
                .is_some_and(|cur| is_npu_locked(&cur.name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionCommit {
    pub op: TransactionOp,
    pub plugin_name: String,
    pub dir_name: String,
    pub active: PackageIdentity,
    pub backup: Option<BackupRecord>,
    pub transition_count: u64,
    pub grant_epoch: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExpectedPrecondition {
    pub transition_count: Option<u64>,
    pub grant_epoch: Option<u64>,
}

#[derive(Deserialize)]
struct RawDeckyManifest {
    name: String,
    api_version: Option<u32>,
    #[serde(default)]
    flags: Vec<String>,
    author: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawDeckyPackage {
    version: String,
}

#[derive(Deserialize)]
struct RawNameOnly {
    name: String,
}

/// Fail-closed read-only lock for `Odin3 NPU Power` and any NPU-targeting
/// plugin identifier, preserving ordinary names like `InputPlumber` or `unpublish`.
pub fn is_npu_locked(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(ODIN3_NPU_POWER) || has_npu_token(name)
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

fn displayable(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed == s
        && s.len() <= 256
        && !s.chars().any(char::is_control)
}

/// Validate a single safe plugin folder name strictly against traversal,
/// hidden names, drive prefixes, backslashes, NUL/control characters, and
/// trailing Windows space/dot quirks.
pub fn validate_dir_name(name: &str) -> Result<(), TransactionError> {
    if name.is_empty()
        || name.len() > MAX_DIR_NAME_BYTES
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.trim() != name
        || name.contains(['/', '\\', ':', '\0'])
        || name.chars().any(char::is_control)
    {
        return Err(TransactionError::PathTraversal(format!(
            "invalid plugin directory name: {name:?}"
        )));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(TransactionError::PathTraversal(format!(
            "invalid plugin directory name: {name:?}"
        ))),
    }
}

/// Validate a relative POSIX path inside a staged plugin archive or tree.
/// Rejects empty paths, leading slashes, backslashes, drive colons, NUL/control
/// chars, `.` or `..` segments, empty segments, and excessive nesting depth.
pub fn validate_rel_path(rel: &str) -> Result<Vec<String>, TransactionError> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains(['\\', ':', '\0'])
        || rel.chars().any(char::is_control)
    {
        return Err(TransactionError::PathTraversal(format!(
            "disallowed relative path: {rel:?}"
        )));
    }
    let mut parts = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || seg.len() > MAX_DIR_NAME_BYTES
        {
            return Err(TransactionError::PathTraversal(format!(
                "disallowed path segment {seg:?} in {rel:?}"
            )));
        }
        parts.push(seg.to_owned());
    }
    if parts.is_empty() {
        return Err(TransactionError::PathTraversal("empty relative path".into()));
    }
    if parts.len() > MAX_STAGE_DEPTH + 1 {
        return Err(TransactionError::LimitExceeded(
            "relative path exceeds maximum depth".into(),
        ));
    }
    for comp in Path::new(rel).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(TransactionError::PathTraversal(format!(
                "non-normal path component in {rel:?}"
            )));
        }
    }
    Ok(parts)
}

fn validate_sha256_hex(digest: &str) -> Result<String, TransactionError> {
    let lower = digest.trim().to_ascii_lowercase();
    if lower.len() != 64 || !lower.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(TransactionError::ChecksumMismatch {
            expected: digest.to_owned(),
            actual: "<invalid-sha256-format>".into(),
        });
    }
    Ok(lower)
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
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

fn map_io_err(path: &Path, err: io::Error) -> TransactionError {
    if err.kind() == ErrorKind::PermissionDenied {
        TransactionError::PermissionDenied(format!("{}: {err}", path.display()))
    } else {
        TransactionError::Io(format!("{}: {err}", path.display()))
    }
}

fn check_plain_dir(dir: &Path) -> Result<fs::Metadata, TransactionError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| map_io_err(dir, e))?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(TransactionError::UnsafeFileType(format!(
            "directory is symlink, reparse point, or not a directory: {}",
            dir.display()
        )));
    }
    Ok(meta)
}

fn check_dir_writable(dir: &Path) -> Result<(), TransactionError> {
    let meta = check_plain_dir(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o222 == 0 {
            return Err(TransactionError::PermissionDenied(format!(
                "directory is read-only: {}",
                dir.display()
            )));
        }
    }
    #[cfg(not(unix))]
    {
        if meta.permissions().readonly() {
            return Err(TransactionError::PermissionDenied(format!(
                "directory is read-only: {}",
                dir.display()
            )));
        }
    }
    Ok(())
}

fn check_plain_regular_file(path: &Path) -> Result<fs::Metadata, TransactionError> {
    let meta = fs::symlink_metadata(path).map_err(|e| map_io_err(path, e))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(TransactionError::UnsafeFileType(format!(
            "expected plain regular file: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(TransactionError::UnsafeFileType(format!(
                "multi-linked file refused: {}",
                path.display()
            )));
        }
    }
    Ok(meta)
}

fn read_regular_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, TransactionError> {
    let meta = check_plain_regular_file(path)?;
    if meta.len() > limit {
        return Err(TransactionError::LimitExceeded(format!(
            "{} exceeds {limit} bytes",
            path.display()
        )));
    }
    let file = File::open(path).map_err(|e| map_io_err(path, e))?;
    let opened_meta = file.metadata().map_err(|e| map_io_err(path, e))?;
    if !opened_meta.is_file() {
        return Err(TransactionError::UnsafeFileType(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| map_io_err(path, e))?;
    if buf.len() as u64 > limit {
        return Err(TransactionError::LimitExceeded(format!(
            "{} exceeded {limit} bytes while reading",
            path.display()
        )));
    }
    Ok(buf)
}

fn hash_regular_bounded(path: &Path, limit: u64) -> Result<([u8; 32], u64), TransactionError> {
    let meta = check_plain_regular_file(path)?;
    if meta.len() > limit {
        return Err(TransactionError::LimitExceeded(format!(
            "{} exceeds {limit} bytes",
            path.display()
        )));
    }
    let mut file = File::open(path).map_err(|e| map_io_err(path, e))?;
    let opened_meta = file.metadata().map_err(|e| map_io_err(path, e))?;
    if !opened_meta.is_file() {
        return Err(TransactionError::UnsafeFileType(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| map_io_err(path, e))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limit {
            return Err(TransactionError::LimitExceeded(format!(
                "{} exceeded {limit} bytes while hashing",
                path.display()
            )));
        }
        hasher.update(&buf[..n]);
    }
    Ok((hasher.finalize(), total))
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
        prefix: &mut Vec<String>,
        depth: usize,
    ) -> Result<(), TransactionError> {
        if depth > MAX_STAGE_DEPTH {
            return Err(TransactionError::LimitExceeded(
                "directory depth exceeded".into(),
            ));
        }
        check_plain_dir(dir)?;

        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        for item in fs::read_dir(dir).map_err(|e| map_io_err(dir, e))? {
            let item = item.map_err(|e| map_io_err(dir, e))?;
            let raw_name = item.file_name();
            let name = raw_name
                .into_string()
                .map_err(|_| TransactionError::PathTraversal("non-UTF-8 entry name".into()))?;
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains(['/', '\\', '\0'])
            {
                return Err(TransactionError::PathTraversal(format!(
                    "unsafe entry name: {name:?}"
                )));
            }
            entries.push((name, item.path()));
        }
        entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        for (name, child_path) in entries {
            let meta = fs::symlink_metadata(&child_path).map_err(|e| map_io_err(&child_path, e))?;
            if is_symlink_or_reparse(&meta) {
                return Err(TransactionError::UnsafeFileType(format!(
                    "symlink or reparse point in tree: {}",
                    child_path.display()
                )));
            }
            if meta.is_dir() {
                self.dir_count += 1;
                if self.dir_count > MAX_STAGE_DIRS {
                    return Err(TransactionError::LimitExceeded(
                        "directory count exceeded".into(),
                    ));
                }
                prefix.push(name);
                self.walk(&child_path, prefix, depth + 1)?;
                prefix.pop();
            } else if meta.is_file() {
                if self.files.len() >= MAX_STAGE_FILES {
                    return Err(TransactionError::LimitExceeded(
                        "file count exceeded".into(),
                    ));
                }
                let remaining = MAX_STAGE_TOTAL_BYTES.saturating_sub(self.total_bytes);
                let (digest, len) =
                    hash_regular_bounded(&child_path, MAX_STAGE_FILE_BYTES.min(remaining))?;
                self.total_bytes = self.total_bytes.saturating_add(len);
                prefix.push(name);
                let rel_bytes = prefix.join("/").into_bytes();
                self.files.push((rel_bytes, len, digest));
                prefix.pop();
            } else {
                return Err(TransactionError::UnsafeFileType(format!(
                    "special file in tree: {}",
                    child_path.display()
                )));
            }
        }
        Ok(())
    }
}

/// Compute the domain-separated canonical SHA-256 digest, file count, and total
/// byte size of a directory tree without following symlinks or reparse points.
pub fn canonical_tree_sha256(dir: &Path) -> Result<(String, usize, u64), TransactionError> {
    check_plain_dir(dir)?;
    let mut scan = TreeScan::default();
    let mut prefix = Vec::new();
    scan.walk(dir, &mut prefix, 0)?;
    scan.files.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256Hasher::new();
    hasher.update(TREE_DIGEST_DOMAIN);
    for (rel_bytes, len, digest) in &scan.files {
        hasher.update(&(rel_bytes.len() as u64).to_le_bytes());
        hasher.update(rel_bytes);
        hasher.update(b"\0");
        hasher.update(&len.to_le_bytes());
        hasher.update(digest);
    }

    Ok((hex_lower(&hasher.finalize()), scan.files.len(), scan.total_bytes))
}

/// Inspect and strictly validate a Decky plugin directory (`plugin.json`,
/// `package.json`, `dist/index.js`, NPU redline lock, symlink/reparse guards,
/// and canonical SHA-256 tree digest).
pub fn inspect_package_dir(dir: &Path) -> Result<PackageIdentity, TransactionError> {
    check_plain_dir(dir)?;

    let manifest_bytes =
        read_regular_bounded(&dir.join("plugin.json"), MAX_MANIFEST_BYTES).map_err(|err| {
            match err {
                TransactionError::UnsafeFileType(_) | TransactionError::LimitExceeded(_) => err,
                _ => TransactionError::InvalidManifest("missing or unreadable plugin.json".into()),
            }
        })?;
    let manifest: RawDeckyManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| TransactionError::InvalidManifest("invalid plugin.json JSON".into()))?;
    if is_npu_locked(&manifest.name) {
        return Err(TransactionError::ReadOnlyLocked);
    }
    if !displayable(&manifest.name) {
        return Err(TransactionError::InvalidManifest("invalid plugin name".into()));
    }
    let Some(api_version @ (0 | 1 | 2 | 3)) = manifest.api_version else {
        return Err(TransactionError::InvalidManifest(
            "unsupported or missing api_version (expected 0..=3)".into(),
        ));
    };
    if manifest.flags.len() > MAX_FLAGS || manifest.flags.iter().any(|f| !displayable(f)) {
        return Err(TransactionError::InvalidManifest("invalid plugin flags".into()));
    }
    let root = manifest.flags.iter().any(|f| f == "root");
    let author = match manifest.author {
        Some(serde_json::Value::String(s)) if displayable(&s) => Some(s),
        _ => None,
    };

    let package_bytes =
        read_regular_bounded(&dir.join("package.json"), MAX_MANIFEST_BYTES).map_err(|err| {
            match err {
                TransactionError::UnsafeFileType(_) | TransactionError::LimitExceeded(_) => err,
                _ => TransactionError::InvalidManifest("missing or unreadable package.json".into()),
            }
        })?;
    let package: RawDeckyPackage = serde_json::from_slice(&package_bytes)
        .map_err(|_| TransactionError::InvalidManifest("invalid package.json JSON".into()))?;
    if !displayable(&package.version) {
        return Err(TransactionError::InvalidManifest(
            "invalid package.json version".into(),
        ));
    }

    let dist_dir = dir.join("dist");
    let dist_meta = fs::symlink_metadata(&dist_dir)
        .map_err(|_| TransactionError::InvalidManifest("missing dist directory".into()))?;
    if is_symlink_or_reparse(&dist_meta) || !dist_meta.is_dir() {
        return Err(TransactionError::UnsafeFileType("dist directory".into()));
    }
    let entry_bytes =
        read_regular_bounded(&dist_dir.join("index.js"), MAX_ENTRY_BYTES).map_err(|err| {
            match err {
                TransactionError::UnsafeFileType(_) | TransactionError::LimitExceeded(_) => err,
                _ => TransactionError::InvalidManifest(
                    "missing or unreadable dist/index.js".into(),
                ),
            }
        })?;
    let entry_text = std::str::from_utf8(&entry_bytes).map_err(|_| {
        TransactionError::InvalidManifest("dist/index.js is not valid UTF-8".into())
    })?;
    if entry_text.trim().is_empty() {
        return Err(TransactionError::InvalidManifest(
            "dist/index.js must not be empty".into(),
        ));
    }

    let (sha256, file_count, total_bytes) = canonical_tree_sha256(dir)?;
    Ok(PackageIdentity {
        name: manifest.name,
        version: package.version,
        api_version,
        root,
        author,
        sha256,
        file_count,
        total_bytes,
    })
}

fn check_live_not_npu_locked(live_dir: &Path) -> Result<(), TransactionError> {
    if let Some(leaf) = live_dir.file_name().and_then(|n| n.to_str())
        && is_npu_locked(leaf)
    {
        return Err(TransactionError::ReadOnlyLocked);
    }
    if let Ok(bytes) = read_regular_bounded(&live_dir.join("plugin.json"), MAX_MANIFEST_BYTES)
        && let Ok(raw) = serde_json::from_slice::<RawNameOnly>(&bytes)
        && is_npu_locked(&raw.name)
    {
        return Err(TransactionError::ReadOnlyLocked);
    }
    Ok(())
}

fn ensure_no_duplicate_name(
    plugins_root: &Path,
    plugin_name: &str,
    ignore_dir: Option<&str>,
) -> Result<(), TransactionError> {
    let mut count = 0usize;
    for item in fs::read_dir(plugins_root).map_err(|e| map_io_err(plugins_root, e))? {
        count += 1;
        if count > MAX_PLUGINS_SCAN {
            return Err(TransactionError::LimitExceeded(
                "plugins directory entries exceeded".into(),
            ));
        }
        let item = item.map_err(|e| map_io_err(plugins_root, e))?;
        let leaf = item.file_name();
        let Some(leaf_str) = leaf.to_str() else {
            continue;
        };
        if leaf_str.starts_with('.') || ignore_dir == Some(leaf_str) {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            continue;
        }
        if let Ok(bytes) = read_regular_bounded(&path.join("plugin.json"), MAX_MANIFEST_BYTES)
            && let Ok(raw) = serde_json::from_slice::<RawNameOnly>(&bytes)
            && raw.name == plugin_name
        {
            return Err(TransactionError::DuplicatePluginName(
                plugin_name.to_owned(),
            ));
        }
    }
    Ok(())
}

fn find_live_plugin_dir(plugins_root: &Path, plugin_name: &str) -> Result<String, TransactionError> {
    let mut count = 0usize;
    let mut found: Option<String> = None;
    for item in fs::read_dir(plugins_root).map_err(|e| map_io_err(plugins_root, e))? {
        count += 1;
        if count > MAX_PLUGINS_SCAN {
            return Err(TransactionError::LimitExceeded(
                "plugins directory entries exceeded".into(),
            ));
        }
        let item = item.map_err(|e| map_io_err(plugins_root, e))?;
        let leaf = item.file_name();
        let Some(leaf_str) = leaf.to_str() else {
            continue;
        };
        if leaf_str.starts_with('.') {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            continue;
        }
        if let Ok(bytes) = read_regular_bounded(&path.join("plugin.json"), MAX_MANIFEST_BYTES)
            && let Ok(raw) = serde_json::from_slice::<RawNameOnly>(&bytes)
            && raw.name == plugin_name
        {
            if found.is_some() {
                return Err(TransactionError::DuplicatePluginName(
                    plugin_name.to_owned(),
                ));
            }
            found = Some(leaf_str.to_owned());
        }
    }
    found.ok_or_else(|| TransactionError::NotInstalled(plugin_name.to_owned()))
}

struct DirGuard(Option<PathBuf>);

impl DirGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }
    fn disarm(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = remove_dir_tree_safe(&dir);
        }
    }
}

fn remove_dir_tree_safe(path: &Path) -> Result<(), TransactionError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(map_io_err(path, e)),
    };
    if is_symlink_or_reparse(&meta) {
        return Err(TransactionError::UnsafeFileType(format!(
            "refusing to remove linked path: {}",
            path.display()
        )));
    }
    if meta.is_file() {
        fs::remove_file(path).map_err(|e| map_io_err(path, e))?;
        return Ok(());
    }
    if !meta.is_dir() {
        return Err(TransactionError::UnsafeFileType(format!(
            "refusing to remove non-directory: {}",
            path.display()
        )));
    }
    for item in fs::read_dir(path).map_err(|e| map_io_err(path, e))? {
        let item = item.map_err(|e| map_io_err(path, e))?;
        remove_dir_tree_safe(&item.path())?;
    }
    fs::remove_dir(path).map_err(|e| map_io_err(path, e))
}

fn copy_regular_file(src: &Path, dst: &Path, limit: u64) -> Result<u64, TransactionError> {
    let meta = check_plain_regular_file(src)?;
    if meta.len() > limit {
        return Err(TransactionError::LimitExceeded(format!(
            "{} exceeds {limit} bytes",
            src.display()
        )));
    }
    let mut reader = File::open(src).map_err(|e| map_io_err(src, e))?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| map_io_err(dst, e))?;

    let mut buf = [0u8; 16 * 1024];
    let mut copied = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| map_io_err(src, e))?;
        if n == 0 {
            break;
        }
        copied = copied.saturating_add(n as u64);
        if copied > limit {
            return Err(TransactionError::LimitExceeded(format!(
                "{} exceeded {limit} bytes during copy",
                src.display()
            )));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| map_io_err(dst, e))?;
    }
    writer.sync_all().map_err(|e| map_io_err(dst, e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = (meta.permissions().mode() & 0o755) | 0o600;
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(mode));
    }

    Ok(copied)
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    depth: usize,
    dir_count: &mut usize,
    file_count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), TransactionError> {
    if depth > MAX_STAGE_DEPTH {
        return Err(TransactionError::LimitExceeded(
            "directory depth exceeded".into(),
        ));
    }
    check_plain_dir(src)?;
    if depth != 0 {
        fs::create_dir(dst).map_err(|e| map_io_err(dst, e))?;
    }

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for item in fs::read_dir(src).map_err(|e| map_io_err(src, e))? {
        let item = item.map_err(|e| map_io_err(src, e))?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| TransactionError::PathTraversal("non-UTF-8 entry name".into()))?;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\\', '\0'])
        {
            return Err(TransactionError::PathTraversal(format!(
                "unsafe entry name: {name:?}"
            )));
        }
        entries.push((name, item.path()));
    }
    entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    for (name, child_src) in entries {
        let meta = fs::symlink_metadata(&child_src).map_err(|e| map_io_err(&child_src, e))?;
        if is_symlink_or_reparse(&meta) {
            return Err(TransactionError::UnsafeFileType(format!(
                "symlink or reparse point in source tree: {}",
                child_src.display()
            )));
        }
        let child_dst = dst.join(&name);
        if meta.is_dir() {
            *dir_count += 1;
            if *dir_count > MAX_STAGE_DIRS {
                return Err(TransactionError::LimitExceeded(
                    "directory count exceeded".into(),
                ));
            }
            copy_dir_recursive(
                &child_src,
                &child_dst,
                depth + 1,
                dir_count,
                file_count,
                total_bytes,
            )?;
        } else if meta.is_file() {
            *file_count += 1;
            if *file_count > MAX_STAGE_FILES {
                return Err(TransactionError::LimitExceeded(
                    "file count exceeded".into(),
                ));
            }
            let remaining = MAX_STAGE_TOTAL_BYTES.saturating_sub(*total_bytes);
            let copied =
                copy_regular_file(&child_src, &child_dst, MAX_STAGE_FILE_BYTES.min(remaining))?;
            *total_bytes = total_bytes.saturating_add(copied);

            #[cfg(test)]
            {
                let should_fail = TEST_FAULTS.with(|f| {
                    let mut st = f.borrow_mut();
                    st.copied_files += 1;
                    st.fail_copy_after_files
                        .is_some_and(|limit| st.copied_files >= limit)
                });
                if should_fail {
                    return Err(TransactionError::InterruptedCopy(format!(
                        "simulated interrupted copy after copying {}",
                        name
                    )));
                }
            }
        } else {
            return Err(TransactionError::UnsafeFileType(format!(
                "special file in source tree: {}",
                child_src.display()
            )));
        }
    }
    Ok(())
}

fn copy_verified_tree(
    src: &Path,
    dst: &Path,
    expected_sha256: &str,
) -> Result<(String, usize, u64), TransactionError> {
    fs::create_dir(dst).map_err(|e| map_io_err(dst, e))?;
    let mut guard = DirGuard::new(dst.to_path_buf());
    let (mut dirs, mut files, mut bytes) = (0usize, 0usize, 0u64);
    copy_dir_recursive(src, dst, 0, &mut dirs, &mut files, &mut bytes)?;
    let (actual_sha, count, total) = canonical_tree_sha256(dst)?;
    if actual_sha != expected_sha256 {
        return Err(TransactionError::ChecksumMismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_sha,
        });
    }
    guard.disarm();
    Ok((actual_sha, count, total))
}

fn copy_verified_package_tree(
    src: &Path,
    dst: &Path,
    expected: &PackageIdentity,
) -> Result<PackageIdentity, TransactionError> {
    fs::create_dir(dst).map_err(|e| map_io_err(dst, e))?;
    let mut guard = DirGuard::new(dst.to_path_buf());
    let (mut dirs, mut files, mut bytes) = (0usize, 0usize, 0u64);
    copy_dir_recursive(src, dst, 0, &mut dirs, &mut files, &mut bytes)?;
    let readback = inspect_package_dir(dst)?;
    if &readback != expected {
        return Err(TransactionError::ChecksumMismatch {
            expected: expected.sha256.clone(),
            actual: readback.sha256,
        });
    }
    guard.disarm();
    Ok(readback)
}

fn write_verified_entries_tree(
    entries: &[(&str, &[u8])],
    dst: &Path,
) -> Result<(), TransactionError> {
    if entries.is_empty() {
        return Err(TransactionError::InvalidManifest(
            "package contains no files".into(),
        ));
    }
    if entries.len() > MAX_STAGE_FILES {
        return Err(TransactionError::LimitExceeded(
            "entry count exceeds maximum".into(),
        ));
    }

    fs::create_dir(dst).map_err(|e| map_io_err(dst, e))?;
    let mut guard = DirGuard::new(dst.to_path_buf());
    let canon_dst = fs::canonicalize(dst).map_err(|e| map_io_err(dst, e))?;

    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    let mut created_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut total_bytes = 0u64;

    for &(raw_rel, data) in entries {
        let segments = validate_rel_path(raw_rel)?;
        let normalized = segments.join("/");
        if !seen_paths.insert(normalized.clone()) {
            return Err(TransactionError::PathTraversal(format!(
                "duplicate entry path: {normalized:?}"
            )));
        }
        if data.len() as u64 > MAX_STAGE_FILE_BYTES {
            return Err(TransactionError::LimitExceeded(format!(
                "entry {normalized} exceeds max file size"
            )));
        }
        total_bytes = total_bytes.saturating_add(data.len() as u64);
        if total_bytes > MAX_STAGE_TOTAL_BYTES {
            return Err(TransactionError::LimitExceeded(
                "total package bytes exceed limit".into(),
            ));
        }

        let mut cur = dst.to_path_buf();
        for dir_seg in &segments[..segments.len() - 1] {
            cur.push(dir_seg);
            if !created_dirs.contains(&cur) {
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                            return Err(TransactionError::UnsafeFileType(format!(
                                "parent path is not a plain directory: {}",
                                cur.display()
                            )));
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        if created_dirs.len() >= MAX_STAGE_DIRS {
                            return Err(TransactionError::LimitExceeded(
                                "directory count exceeded".into(),
                            ));
                        }
                        fs::create_dir(&cur).map_err(|e| map_io_err(&cur, e))?;
                    }
                    Err(e) => return Err(map_io_err(&cur, e)),
                }
                created_dirs.insert(cur.clone());
            }
        }

        let target = cur.join(&segments[segments.len() - 1]);
        let canon_parent = fs::canonicalize(&cur).map_err(|e| map_io_err(&cur, e))?;
        if !canon_parent.starts_with(&canon_dst) {
            return Err(TransactionError::PathTraversal(format!(
                "entry escapes staging directory: {raw_rel:?}"
            )));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| map_io_err(&target, e))?;
        f.write_all(data).map_err(|e| map_io_err(&target, e))?;
        f.sync_all().map_err(|e| map_io_err(&target, e))?;
    }

    guard.disarm();
    Ok(())
}

/// Swap `live_dir` and `replacement_dir` using an unoccupied `hold_dir` inside
/// the private staging work root. If moving `replacement_dir` into `live_dir`
/// fails, `hold_dir` is atomically moved back to `live_dir` before returning.
fn atomic_swap_with_hold(
    live_dir: &Path,
    replacement_dir: &Path,
    hold_dir: &Path,
) -> Result<(), TransactionError> {
    if fs::symlink_metadata(hold_dir).is_ok() {
        return Err(TransactionError::PreconditionChanged(format!(
            "hold path already exists: {}",
            hold_dir.display()
        )));
    }
    fs::rename(live_dir, hold_dir).map_err(|e| map_io_err(live_dir, e))?;

    #[cfg(test)]
    let inject_rename_fail = TEST_FAULTS.with(|f| {
        let mut st = f.borrow_mut();
        let flag = st.fail_rename_to_live;
        st.fail_rename_to_live = false;
        flag
    });
    #[cfg(not(test))]
    let inject_rename_fail = false;

    let second = if inject_rename_fail {
        Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "simulated rename-to-live failure",
        ))
    } else {
        fs::rename(replacement_dir, live_dir)
    };

    if let Err(err) = second {
        if let Err(restore_err) = fs::rename(hold_dir, live_dir) {
            return Err(TransactionError::RollbackFailed {
                cause: format!("{}: {err}", live_dir.display()),
                recovery: format!("{}: {restore_err}", hold_dir.display()),
            });
        }
        return Err(map_io_err(live_dir, err));
    }
    Ok(())
}

fn unique_token(prefix: &str) -> String {
    let seq = TX_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{}-{seq}-{nanos}", std::process::id())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_state_from_root(staging_root: &Path) -> Result<TransactionState, TransactionError> {
    let state_path = staging_root.join(STATE_FILE);
    match fs::symlink_metadata(&state_path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(TransactionError::StateCorrupt(
                    "state.json must be a plain regular file".into(),
                ));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(TransactionState::empty()),
        Err(e) => return Err(map_io_err(&state_path, e)),
    }
    let bytes = read_regular_bounded(&state_path, MAX_STATE_BYTES)
        .map_err(|e| TransactionError::StateCorrupt(e.to_string()))?;
    let state: TransactionState = serde_json::from_slice(&bytes)
        .map_err(|e| TransactionError::StateCorrupt(format!("invalid JSON: {e}")))?;
    if state.format != STATE_FORMAT_VERSION {
        return Err(TransactionError::StateCorrupt(format!(
            "unsupported state format version {}",
            state.format
        )));
    }
    for (key, rec) in &state.plugins {
        if key != &rec.plugin_name
            || is_npu_locked(&rec.plugin_name)
            || is_npu_locked(&rec.dir_name)
            || validate_dir_name(&rec.dir_name).is_err()
        {
            return Err(TransactionError::StateCorrupt(format!(
                "invalid plugin record for {key:?}"
            )));
        }
    }
    Ok(state)
}

fn save_state_atomic(
    staging_root: &Path,
    state: &TransactionState,
) -> Result<(), TransactionError> {
    check_dir_writable(staging_root)?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| TransactionError::Io(format!("serialize state.json: {e}")))?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(TransactionError::LimitExceeded(
            "state.json exceeds size bound".into(),
        ));
    }

    let tmp_path = staging_root.join(format!(".{}.tmp", unique_token("state")));
    let final_path = staging_root.join(STATE_FILE);

    let write_res = (|| -> Result<(), TransactionError> {
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| map_io_err(&tmp_path, e))?;
            f.write_all(&bytes)
                .map_err(|e| map_io_err(&tmp_path, e))?;
            f.sync_all().map_err(|e| map_io_err(&tmp_path, e))?;
        }

        #[cfg(test)]
        let inject_save_fail = TEST_FAULTS.with(|f| {
            let mut st = f.borrow_mut();
            let flag = st.fail_state_save;
            st.fail_state_save = false;
            flag
        });
        #[cfg(not(test))]
        let inject_save_fail = false;

        if inject_save_fail {
            return Err(TransactionError::PermissionDenied(
                "simulated state.json commit failure".into(),
            ));
        }

        fs::rename(&tmp_path, &final_path).map_err(|e| map_io_err(&final_path, e))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn ensure_private_layout(staging_root: &Path) -> Result<(), TransactionError> {
    if !staging_root.exists() {
        fs::create_dir_all(staging_root).map_err(|e| map_io_err(staging_root, e))?;
    }
    check_dir_writable(staging_root)?;
    for sub in [WORK_DIR, BACKUPS_DIR] {
        let p = staging_root.join(sub);
        if !p.exists() {
            fs::create_dir(&p).map_err(|e| map_io_err(&p, e))?;
        }
        check_dir_writable(&p)?;
    }
    Ok(())
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    // First normalize `.` and `..` lexically where possible, then canonicalize
    // the deepest existing ancestor so Windows `\\?\` prefixes and Unix
    // symlinks compare identically even when the leaf directory does not exist yet.
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(comp.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur: &Path = &normalized;
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            return normalized;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return normalized;
        };
        cur = parent;
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ca = canonicalize_best_effort(a);
    let cb = canonicalize_best_effort(b);
    ca == cb || ca.starts_with(&cb) || cb.starts_with(&ca)
}

/// Store encapsulating atomic Decky plugin install, update/migration, rollback,
/// and uninstall transactions over `(plugins_root, staging_root)`.
#[derive(Debug, Clone)]
pub struct TransactionStore {
    plugins_root: PathBuf,
    staging_root: PathBuf,
}

impl TransactionStore {
    /// Construct a store with strictly disjoint `plugins_root` and `staging_root`.
    pub fn new(
        plugins_root: impl Into<PathBuf>,
        staging_root: impl Into<PathBuf>,
    ) -> Result<Self, TransactionError> {
        let plugins_root = plugins_root.into();
        let staging_root = staging_root.into();
        if plugins_root.as_os_str().is_empty() || staging_root.as_os_str().is_empty() {
            return Err(TransactionError::PathTraversal(
                "plugins_root and staging_root must be non-empty".into(),
            ));
        }
        if paths_overlap(&plugins_root, &staging_root) {
            return Err(TransactionError::PathTraversal(
                "staging_root must be strictly disjoint from plugins_root".into(),
            ));
        }
        Ok(Self {
            plugins_root,
            staging_root,
        })
    }

    /// Standard Decky layout: `<homebrew_root>/plugins` and `<homebrew_root>/.aurora-stage`.
    pub fn for_homebrew(homebrew_root: &Path) -> Result<Self, TransactionError> {
        Self::new(
            homebrew_root.join("plugins"),
            homebrew_root.join(".aurora-stage"),
        )
    }

    pub fn plugins_root(&self) -> &Path {
        &self.plugins_root
    }

    pub fn staging_root(&self) -> &Path {
        &self.staging_root
    }

    pub fn work_dir(&self) -> PathBuf {
        self.staging_root.join(WORK_DIR)
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.staging_root.join(BACKUPS_DIR)
    }

    pub fn load_state(&self) -> Result<TransactionState, TransactionError> {
        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        if !self.staging_root.exists() {
            return Ok(TransactionState::empty());
        }
        check_plain_dir(&self.staging_root)?;
        load_state_from_root(&self.staging_root)
    }

    /// Stage an install from an existing verified source directory on disk.
    pub fn stage_install(
        &self,
        source_dir: &Path,
        dir_name: &str,
        expected_sha256: Option<&str>,
    ) -> Result<StagedTransaction, TransactionError> {
        validate_dir_name(dir_name)?;
        if is_npu_locked(dir_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        let expected_digest = expected_sha256.map(validate_sha256_hex).transpose()?;

        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        ensure_private_layout(&self.staging_root)?;
        check_dir_writable(&self.plugins_root)?;

        let state = load_state_from_root(&self.staging_root)?;
        let source_identity = inspect_package_dir(source_dir)?;
        if let Some(exp) = &expected_digest
            && &source_identity.sha256 != exp
        {
            return Err(TransactionError::ChecksumMismatch {
                expected: exp.clone(),
                actual: source_identity.sha256,
            });
        }
        if is_npu_locked(&source_identity.name) {
            return Err(TransactionError::ReadOnlyLocked);
        }

        let live_dir = self.plugins_root.join(dir_name);
        if fs::symlink_metadata(&live_dir).is_ok() {
            return Err(TransactionError::AlreadyInstalled(dir_name.to_owned()));
        }
        ensure_no_duplicate_name(&self.plugins_root, &source_identity.name, None)?;

        let staged_dir = self.work_dir().join(unique_token("install"));
        let verified = copy_verified_package_tree(source_dir, &staged_dir, &source_identity)?;
        let expected_transition = state
            .plugins
            .get(&verified.name)
            .map(|r| r.transition_count);

        Ok(StagedTransaction {
            store: self.clone(),
            preview: TransactionPreview {
                op: TransactionOp::Install,
                plugin_name: verified.name.clone(),
                dir_name: dir_name.to_owned(),
                current: None,
                target: verified.clone(),
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root: verified.root,
                root_escalated: verified.root,
            },
            staged_dir: Some(staged_dir),
            backup_id: None,
            expected_transition,
            expected_grant_epoch: None,
        })
    }

    /// Stage an install directly from in-memory `(relative_path, bytes)` entries,
    /// enforcing strict path-traversal rejection and manifest validation.
    pub fn stage_install_entries(
        &self,
        entries: &[(&str, &[u8])],
        dir_name: &str,
        expected_sha256: Option<&str>,
    ) -> Result<StagedTransaction, TransactionError> {
        validate_dir_name(dir_name)?;
        if is_npu_locked(dir_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        ensure_private_layout(&self.staging_root)?;
        let unpacked = self.work_dir().join(unique_token("unpack"));
        let _guard = DirGuard::new(unpacked.clone());
        write_verified_entries_tree(entries, &unpacked)?;
        self.stage_install(&unpacked, dir_name, expected_sha256)
    }

    /// Stage an atomic update of an already installed plugin directory.
    pub fn stage_update(
        &self,
        source_dir: &Path,
        dir_name: &str,
        expected_sha256: Option<&str>,
    ) -> Result<StagedTransaction, TransactionError> {
        validate_dir_name(dir_name)?;
        if is_npu_locked(dir_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        let expected_digest = expected_sha256.map(validate_sha256_hex).transpose()?;

        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        ensure_private_layout(&self.staging_root)?;
        check_dir_writable(&self.plugins_root)?;

        let state = load_state_from_root(&self.staging_root)?;
        let live_dir = self.plugins_root.join(dir_name);
        match fs::symlink_metadata(&live_dir) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(TransactionError::UnsafeFileType(
                        "live plugin directory".into(),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(TransactionError::NotInstalled(dir_name.to_owned()));
            }
            Err(e) => return Err(map_io_err(&live_dir, e)),
        }
        check_live_not_npu_locked(&live_dir)?;
        check_dir_writable(&live_dir)?;

        let live_identity = inspect_package_dir(&live_dir)?;
        let source_identity = inspect_package_dir(source_dir)?;
        if let Some(exp) = &expected_digest
            && &source_identity.sha256 != exp
        {
            return Err(TransactionError::ChecksumMismatch {
                expected: exp.clone(),
                actual: source_identity.sha256,
            });
        }
        if source_identity.name != live_identity.name {
            return Err(TransactionError::PluginIdentityMismatch {
                expected: live_identity.name,
                actual: source_identity.name,
            });
        }
        if source_identity == live_identity {
            return Err(TransactionError::NoChange);
        }
        ensure_no_duplicate_name(&self.plugins_root, &source_identity.name, Some(dir_name))?;

        let staged_dir = self.work_dir().join(unique_token("update"));
        let verified = copy_verified_package_tree(source_dir, &staged_dir, &source_identity)?;
        let expected_transition = state
            .plugins
            .get(&verified.name)
            .map(|r| r.transition_count);
        let root_escalated = verified.root && !live_identity.root;

        Ok(StagedTransaction {
            store: self.clone(),
            preview: TransactionPreview {
                op: TransactionOp::Update,
                plugin_name: verified.name.clone(),
                dir_name: dir_name.to_owned(),
                current: Some(live_identity),
                target: verified.clone(),
                will_create_backup: true,
                will_invalidate_grants: true,
                requests_root: verified.root,
                root_escalated,
            },
            staged_dir: Some(staged_dir),
            backup_id: None,
            expected_transition,
            expected_grant_epoch: None,
        })
    }

    /// Stage an update directly from in-memory `(relative_path, bytes)` entries.
    pub fn stage_update_entries(
        &self,
        entries: &[(&str, &[u8])],
        dir_name: &str,
        expected_sha256: Option<&str>,
    ) -> Result<StagedTransaction, TransactionError> {
        validate_dir_name(dir_name)?;
        if is_npu_locked(dir_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        ensure_private_layout(&self.staging_root)?;
        let unpacked = self.work_dir().join(unique_token("unpack"));
        let _guard = DirGuard::new(unpacked.clone());
        write_verified_entries_tree(entries, &unpacked)?;
        self.stage_update(&unpacked, dir_name, expected_sha256)
    }

    /// Stage a verified rollback (`P09b.08`) from the plugin's recorded backup.
    pub fn stage_rollback(
        &self,
        plugin_name: &str,
        expected: Option<ExpectedPrecondition>,
    ) -> Result<StagedTransaction, TransactionError> {
        if is_npu_locked(plugin_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        if !displayable(plugin_name) {
            return Err(TransactionError::InvalidManifest(
                "invalid plugin name".into(),
            ));
        }

        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        ensure_private_layout(&self.staging_root)?;
        check_dir_writable(&self.plugins_root)?;

        let state = load_state_from_root(&self.staging_root)?;
        let record = state
            .plugins
            .get(plugin_name)
            .ok_or(TransactionError::NoRollbackBackup)?;
        if let Some(pre) = expected {
            if let Some(want_tx) = pre.transition_count
                && record.transition_count != want_tx
            {
                return Err(TransactionError::PreconditionChanged(format!(
                    "expected transition_count {want_tx}, found {}",
                    record.transition_count
                )));
            }
            if let Some(want_epoch) = pre.grant_epoch
                && record.grant_epoch != want_epoch
            {
                return Err(TransactionError::PreconditionChanged(format!(
                    "expected grant_epoch {want_epoch}, found {}",
                    record.grant_epoch
                )));
            }
        }
        let backup = record
            .backup
            .as_ref()
            .ok_or(TransactionError::NoRollbackBackup)?;
        validate_dir_name(&backup.dir_name)?;
        validate_dir_name(&backup.backup_id)?;
        if is_npu_locked(&backup.dir_name) || is_npu_locked(&backup.identity.name) {
            return Err(TransactionError::ReadOnlyLocked);
        }

        let backup_root = self.backups_dir().join(&backup.backup_id);
        let backup_plugin_dir = backup_root.join("plugin");
        if fs::symlink_metadata(&backup_plugin_dir).is_err() {
            return Err(TransactionError::BackupMissing);
        }
        let backup_identity = inspect_package_dir(&backup_plugin_dir)?;
        if backup_identity != backup.identity {
            return Err(TransactionError::ChecksumMismatch {
                expected: backup.identity.sha256.clone(),
                actual: backup_identity.sha256,
            });
        }
        if let Some(expected_settings) = &backup.settings {
            let backup_settings_dir = backup_root.join("settings");
            if fs::symlink_metadata(&backup_settings_dir).is_err() {
                return Err(TransactionError::BackupMissing);
            }
            let (sha, count, bytes) = canonical_tree_sha256(&backup_settings_dir)?;
            if sha != expected_settings.sha256
                || count != expected_settings.file_count
                || bytes != expected_settings.total_bytes
            {
                return Err(TransactionError::ChecksumMismatch {
                    expected: expected_settings.sha256.clone(),
                    actual: sha,
                });
            }
        }

        let live_dir = self.plugins_root.join(&record.dir_name);
        if fs::symlink_metadata(&live_dir).is_err() {
            return Err(TransactionError::NotInstalled(record.dir_name.clone()));
        }
        check_live_not_npu_locked(&live_dir)?;
        check_dir_writable(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;
        if live_identity.name != plugin_name {
            return Err(TransactionError::PluginIdentityMismatch {
                expected: plugin_name.to_owned(),
                actual: live_identity.name,
            });
        }

        let staged_dir = self.work_dir().join(unique_token("rollback"));
        let verified =
            copy_verified_package_tree(&backup_plugin_dir, &staged_dir, &backup.identity)?;
        let root_escalated = verified.root && !live_identity.root;

        Ok(StagedTransaction {
            store: self.clone(),
            preview: TransactionPreview {
                op: TransactionOp::Rollback,
                plugin_name: verified.name.clone(),
                dir_name: record.dir_name.clone(),
                current: Some(live_identity),
                target: verified.clone(),
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root: verified.root,
                root_escalated,
            },
            staged_dir: Some(staged_dir),
            backup_id: Some(backup.backup_id.clone()),
            expected_transition: Some(record.transition_count),
            expected_grant_epoch: expected.and_then(|e| e.grant_epoch),
        })
    }

    /// Stage an atomic uninstall of an installed plugin (rejecting NPU-locked plugins).
    pub fn stage_uninstall(&self, plugin_name: &str) -> Result<StagedTransaction, TransactionError> {
        if is_npu_locked(plugin_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }
        if !displayable(plugin_name) {
            return Err(TransactionError::InvalidManifest(
                "invalid plugin name".into(),
            ));
        }

        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        ensure_private_layout(&self.staging_root)?;
        check_dir_writable(&self.plugins_root)?;

        let state = load_state_from_root(&self.staging_root)?;
        let dir_name = if let Some(record) = state.plugins.get(plugin_name) {
            validate_dir_name(&record.dir_name)?;
            if fs::symlink_metadata(self.plugins_root.join(&record.dir_name)).is_ok() {
                record.dir_name.clone()
            } else {
                find_live_plugin_dir(&self.plugins_root, plugin_name)?
            }
        } else {
            find_live_plugin_dir(&self.plugins_root, plugin_name)?
        };
        validate_dir_name(&dir_name)?;
        if is_npu_locked(&dir_name) {
            return Err(TransactionError::ReadOnlyLocked);
        }

        let live_dir = self.plugins_root.join(&dir_name);
        check_live_not_npu_locked(&live_dir)?;
        check_dir_writable(&live_dir)?;
        let live_identity = inspect_package_dir(&live_dir)?;
        if live_identity.name != plugin_name {
            return Err(TransactionError::PluginIdentityMismatch {
                expected: plugin_name.to_owned(),
                actual: live_identity.name,
            });
        }

        let expected_transition = state
            .plugins
            .get(plugin_name)
            .map(|r| r.transition_count);
        let requests_root = live_identity.root;
        Ok(StagedTransaction {
            store: self.clone(),
            preview: TransactionPreview {
                op: TransactionOp::Uninstall,
                plugin_name: live_identity.name.clone(),
                dir_name,
                current: Some(live_identity.clone()),
                target: live_identity,
                will_create_backup: false,
                will_invalidate_grants: true,
                requests_root,
                root_escalated: false,
            },
            staged_dir: None,
            backup_id: None,
            expected_transition,
            expected_grant_epoch: None,
        })
    }
}

/// Non-cloneable staged plugin transaction. Dropping without committing removes
/// all private staging artifacts cleanly with zero mutations to live trees.
pub struct StagedTransaction {
    store: TransactionStore,
    preview: TransactionPreview,
    staged_dir: Option<PathBuf>,
    backup_id: Option<String>,
    expected_transition: Option<u64>,
    expected_grant_epoch: Option<u64>,
}

impl Drop for StagedTransaction {
    fn drop(&mut self) {
        if let Some(dir) = self.staged_dir.take() {
            let _ = remove_dir_tree_safe(&dir);
        }
    }
}

impl StagedTransaction {
    pub fn preview(&self) -> &TransactionPreview {
        &self.preview
    }

    /// Explicitly cancel the staged transaction and delete private staging files.
    pub fn cancel(self) {
        drop(self);
    }

    /// Commit the staged transaction without a companion settings tree.
    pub fn commit(self) -> Result<TransactionCommit, TransactionError> {
        self.commit_internal(None::<(&Path, fn(&Path) -> Result<(), String>)>)
    }

    /// Commit an `Update` (with lossless settings backup + atomic staged
    /// migration) or a `Rollback` (restoring both plugin and settings backup
    /// trees atomically). Any failure compensates BOTH trees byte-for-byte.
    pub fn commit_with_settings<F>(
        self,
        settings_dir: &Path,
        migrate: F,
    ) -> Result<TransactionCommit, TransactionError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        self.commit_internal(Some((settings_dir, migrate)))
    }

    fn commit_internal<F>(
        mut self,
        settings_ctx: Option<(&Path, F)>,
    ) -> Result<TransactionCommit, TransactionError>
    where
        F: FnOnce(&Path) -> Result<(), String>,
    {
        if self.preview.touches_protected_package() {
            return Err(TransactionError::ReadOnlyLocked);
        }
        validate_dir_name(&self.preview.dir_name)?;

        let _guard = TX_LOCK
            .lock()
            .map_err(|_| TransactionError::PreconditionChanged("lock poisoned".into()))?;
        ensure_private_layout(&self.store.staging_root)?;
        check_dir_writable(&self.store.plugins_root)?;

        let mut state = load_state_from_root(&self.store.staging_root)?;
        let existing_record = state.plugins.get(&self.preview.plugin_name);
        if existing_record.map(|r| r.transition_count) != self.expected_transition {
            return Err(TransactionError::PreconditionChanged(
                "plugin transition_count changed since staging".into(),
            ));
        }
        if let Some(want_epoch) = self.expected_grant_epoch
            && existing_record.map(|r| r.grant_epoch) != Some(want_epoch)
        {
            return Err(TransactionError::PreconditionChanged(
                "plugin grant_epoch changed since staging".into(),
            ));
        }
        let transition_count = existing_record
            .map_or(0, |r| r.transition_count)
            .checked_add(1)
            .ok_or_else(|| TransactionError::StateCorrupt("transition_count overflow".into()))?;
        let grant_epoch = existing_record
            .map_or(0, |r| r.grant_epoch)
            .checked_add(1)
            .ok_or_else(|| TransactionError::StateCorrupt("grant_epoch overflow".into()))?;

        let superseded_backup_id = existing_record
            .and_then(|r| r.backup.as_ref())
            .map(|b| b.backup_id.clone());

        let staged_identity = if self.preview.op == TransactionOp::Uninstall {
            self.preview.target.clone()
        } else {
            let staged_dir = self
                .staged_dir
                .as_ref()
                .ok_or_else(|| TransactionError::PreconditionChanged("missing staged dir".into()))?;
            let id = inspect_package_dir(staged_dir)?;
            if id != self.preview.target {
                return Err(TransactionError::ChecksumMismatch {
                    expected: self.preview.target.sha256.clone(),
                    actual: id.sha256,
                });
            }
            if is_npu_locked(&id.name) {
                return Err(TransactionError::ReadOnlyLocked);
            }
            id
        };

        let live_dir = self.store.plugins_root.join(&self.preview.dir_name);
        let work_dir = self.store.work_dir();
        let backups_dir = self.store.backups_dir();

        enum PluginUndo {
            RemoveLive,
            RestoreFromHold(PathBuf),
            SwapFromBackup { backup_root: PathBuf, backup_plugin: PathBuf },
            SwapFromHold(PathBuf),
        }

        struct SettingsUndo {
            settings_dir: PathBuf,
            displaced_hold: PathBuf,
            expected_restore_sha256: String,
        }

        let mut settings_undo: Option<SettingsUndo> = None;
        let mut expected_published_settings_sha: Option<(PathBuf, String)> = None;

        let (plugin_undo, displaced_cleanup, created_backup) = match self.preview.op {
            TransactionOp::Install => {
                if fs::symlink_metadata(&live_dir).is_ok() {
                    return Err(TransactionError::AlreadyInstalled(
                        self.preview.dir_name.clone(),
                    ));
                }
                ensure_no_duplicate_name(&self.store.plugins_root, &staged_identity.name, None)?;
                let staged_owned = self
                    .staged_dir
                    .take()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing staged dir".into()))?;
                if let Err(err) = fs::rename(&staged_owned, &live_dir) {
                    let _ = remove_dir_tree_safe(&staged_owned);
                    return Err(map_io_err(&live_dir, err));
                }
                (PluginUndo::RemoveLive, None, None)
            }
            TransactionOp::Update => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing current".into()))?;
                check_live_not_npu_locked(&live_dir)?;
                check_dir_writable(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(TransactionError::PreconditionChanged(
                        "live plugin changed since staging".into(),
                    ));
                }
                if live_identity.name != staged_identity.name {
                    return Err(TransactionError::PluginIdentityMismatch {
                        expected: live_identity.name,
                        actual: staged_identity.name,
                    });
                }
                ensure_no_duplicate_name(
                    &self.store.plugins_root,
                    &staged_identity.name,
                    Some(&self.preview.dir_name),
                )?;

                let new_backup_id = unique_token("bak");
                let backup_root = backups_dir.join(&new_backup_id);
                fs::create_dir(&backup_root).map_err(|e| map_io_err(&backup_root, e))?;
                let mut backup_guard = DirGuard::new(backup_root.clone());

                // Prepare optional settings backup + staged migration BEFORE swapping live plugin!
                let mut staged_settings_work: Option<(PathBuf, PathBuf, String, String)> = None;
                let mut settings_snapshot: Option<SettingsSnapshot> = None;

                if let Some((settings_dir, migrate)) = settings_ctx {
                    check_dir_writable(settings_dir)?;
                    let (orig_sha, orig_count, orig_bytes) = canonical_tree_sha256(settings_dir)?;
                    let backup_settings_dir = backup_root.join("settings");
                    copy_verified_tree(settings_dir, &backup_settings_dir, &orig_sha)?;

                    let staged_settings = work_dir.join(unique_token("settings-stage"));
                    copy_verified_tree(settings_dir, &staged_settings, &orig_sha)?;
                    let mut staged_settings_guard = DirGuard::new(staged_settings.clone());

                    migrate(&staged_settings).map_err(TransactionError::MigrationFailed)?;
                    let (migrated_sha, _, _) = canonical_tree_sha256(&staged_settings)?;
                    staged_settings_guard.disarm();

                    settings_snapshot = Some(SettingsSnapshot {
                        sha256: orig_sha.clone(),
                        file_count: orig_count,
                        total_bytes: orig_bytes,
                    });
                    staged_settings_work = Some((
                        settings_dir.to_path_buf(),
                        staged_settings,
                        orig_sha,
                        migrated_sha,
                    ));
                }

                let mut staged_settings_cleanup = staged_settings_work
                    .as_ref()
                    .map(|(_, path, _, _)| DirGuard::new(path.clone()));

                let staged_owned = self
                    .staged_dir
                    .take()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing staged dir".into()))?;
                let mut staged_guard = DirGuard::new(staged_owned.clone());

                let hold_dir = work_dir.join(unique_token("swap-hold"));
                atomic_swap_with_hold(&live_dir, &staged_owned, &hold_dir)?;
                staged_guard.disarm();

                let backup_plugin_dir = backup_root.join("plugin");
                if let Err(err) = fs::rename(&hold_dir, &backup_plugin_dir) {
                    let restore_hold = work_dir.join(unique_token("restore-hold"));
                    if let Err(rec_err) = atomic_swap_with_hold(&live_dir, &hold_dir, &restore_hold) {
                        return Err(TransactionError::RollbackFailed {
                            cause: format!("{}: {err}", backup_plugin_dir.display()),
                            recovery: rec_err.to_string(),
                        });
                    }
                    let _ = remove_dir_tree_safe(&restore_hold);
                    return Err(map_io_err(&backup_plugin_dir, err));
                }

                // Swap migrated settings into place now that plugin swap succeeded.
                if let Some((settings_dir, staged_settings, orig_sha, migrated_sha)) =
                    staged_settings_work
                {
                    let settings_hold = work_dir.join(unique_token("settings-hold"));
                    if let Err(err) =
                        atomic_swap_with_hold(&settings_dir, &staged_settings, &settings_hold)
                    {
                        // Compensate plugin swap immediately before returning!
                        let restore_hold = work_dir.join(unique_token("restore-hold"));
                        if let Err(rec_err) =
                            atomic_swap_with_hold(&live_dir, &backup_plugin_dir, &restore_hold)
                        {
                            return Err(TransactionError::RollbackFailed {
                                cause: err.to_string(),
                                recovery: rec_err.to_string(),
                            });
                        }
                        let _ = remove_dir_tree_safe(&restore_hold);
                        return Err(err);
                    }
                    if let Some(ref mut g) = staged_settings_cleanup {
                        g.disarm();
                    }
                    expected_published_settings_sha = Some((settings_dir.clone(), migrated_sha));
                    settings_undo = Some(SettingsUndo {
                        settings_dir,
                        displaced_hold: settings_hold,
                        expected_restore_sha256: orig_sha,
                    });
                }

                backup_guard.disarm();
                let created = BackupRecord {
                    backup_id: new_backup_id,
                    dir_name: self.preview.dir_name.clone(),
                    identity: live_identity,
                    settings: settings_snapshot,
                    created_unix_secs: now_unix_secs(),
                };
                (
                    PluginUndo::SwapFromBackup {
                        backup_root,
                        backup_plugin: backup_plugin_dir,
                    },
                    None,
                    Some(created),
                )
            }
            TransactionOp::Rollback => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing current".into()))?;
                let expected_backup_id = self
                    .backup_id
                    .as_deref()
                    .ok_or(TransactionError::NoRollbackBackup)?;
                let existing_backup = state
                    .plugins
                    .get(&self.preview.plugin_name)
                    .and_then(|r| r.backup.as_ref())
                    .ok_or(TransactionError::NoRollbackBackup)?
                    .clone();
                if existing_backup.backup_id != expected_backup_id
                    || existing_backup.identity != staged_identity
                {
                    return Err(TransactionError::PreconditionChanged(
                        "backup record changed since staging".into(),
                    ));
                }

                let backup_root = backups_dir.join(expected_backup_id);
                let backup_plugin_dir = backup_root.join("plugin");
                if fs::symlink_metadata(&backup_plugin_dir).is_err() {
                    return Err(TransactionError::BackupMissing);
                }
                let verified_bak = inspect_package_dir(&backup_plugin_dir)?;
                if verified_bak != existing_backup.identity {
                    return Err(TransactionError::ChecksumMismatch {
                        expected: existing_backup.identity.sha256,
                        actual: verified_bak.sha256,
                    });
                }

                check_live_not_npu_locked(&live_dir)?;
                check_dir_writable(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(TransactionError::PreconditionChanged(
                        "live plugin changed since rollback staging".into(),
                    ));
                }

                // If backup includes settings AND caller supplied settings_dir, verify and stage backup settings first.
                let mut staged_settings_work: Option<(PathBuf, PathBuf, String, String)> = None;
                if let Some((settings_dir, _)) = settings_ctx {
                    if let Some(expected_settings) = &existing_backup.settings {
                        check_dir_writable(settings_dir)?;
                        let (pre_rb_sha, _, _) = canonical_tree_sha256(settings_dir)?;
                        let backup_settings_dir = backup_root.join("settings");
                        if fs::symlink_metadata(&backup_settings_dir).is_err() {
                            return Err(TransactionError::BackupMissing);
                        }
                        let (bak_sha, bak_count, bak_bytes) =
                            canonical_tree_sha256(&backup_settings_dir)?;
                        if bak_sha != expected_settings.sha256
                            || bak_count != expected_settings.file_count
                            || bak_bytes != expected_settings.total_bytes
                        {
                            return Err(TransactionError::ChecksumMismatch {
                                expected: expected_settings.sha256.clone(),
                                actual: bak_sha,
                            });
                        }
                        let staged_settings = work_dir.join(unique_token("settings-rb"));
                        copy_verified_tree(&backup_settings_dir, &staged_settings, &bak_sha)?;
                        staged_settings_work = Some((
                            settings_dir.to_path_buf(),
                            staged_settings,
                            pre_rb_sha,
                            bak_sha,
                        ));
                    }
                }
                let mut staged_settings_cleanup = staged_settings_work
                    .as_ref()
                    .map(|(_, path, _, _)| DirGuard::new(path.clone()));

                let staged_owned = self
                    .staged_dir
                    .take()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing staged dir".into()))?;
                let mut staged_guard = DirGuard::new(staged_owned.clone());
                let hold_dir = work_dir.join(unique_token("rb-hold"));
                atomic_swap_with_hold(&live_dir, &staged_owned, &hold_dir)?;
                staged_guard.disarm();

                if let Some((settings_dir, staged_settings, pre_rb_sha, bak_sha)) =
                    staged_settings_work
                {
                    let settings_hold = work_dir.join(unique_token("settings-rb-hold"));
                    if let Err(err) =
                        atomic_swap_with_hold(&settings_dir, &staged_settings, &settings_hold)
                    {
                        let restore_hold = work_dir.join(unique_token("restore-hold"));
                        if let Err(rec_err) =
                            atomic_swap_with_hold(&live_dir, &hold_dir, &restore_hold)
                        {
                            return Err(TransactionError::RollbackFailed {
                                cause: err.to_string(),
                                recovery: rec_err.to_string(),
                            });
                        }
                        let _ = remove_dir_tree_safe(&restore_hold);
                        return Err(err);
                    }
                    if let Some(ref mut g) = staged_settings_cleanup {
                        g.disarm();
                    }
                    expected_published_settings_sha = Some((settings_dir.clone(), bak_sha));
                    settings_undo = Some(SettingsUndo {
                        settings_dir,
                        displaced_hold: settings_hold,
                        expected_restore_sha256: pre_rb_sha,
                    });
                }

                (
                    PluginUndo::SwapFromHold(hold_dir.clone()),
                    Some(hold_dir),
                    None,
                )
            }
            TransactionOp::Uninstall => {
                let expected_current = self
                    .preview
                    .current
                    .as_ref()
                    .ok_or_else(|| TransactionError::PreconditionChanged("missing current".into()))?;
                check_live_not_npu_locked(&live_dir)?;
                check_dir_writable(&live_dir)?;
                let live_identity = inspect_package_dir(&live_dir)?;
                if &live_identity != expected_current {
                    return Err(TransactionError::PreconditionChanged(
                        "live plugin changed since uninstall staging".into(),
                    ));
                }
                let displaced = work_dir.join(unique_token("uninstall-hold"));
                fs::rename(&live_dir, &displaced).map_err(|e| map_io_err(&live_dir, e))?;
                (
                    PluginUndo::RestoreFromHold(displaced.clone()),
                    Some(displaced),
                    None,
                )
            }
        };

        let compensate = |cause: TransactionError| -> TransactionError {
            tracing::warn!(
                op = ?self.preview.op,
                plugin = %self.preview.plugin_name,
                error = %cause,
                "plugin transaction failed after live swap; executing compensating rollback"
            );
            let rec_res = (|| -> Result<(), TransactionError> {
                if let Some(ref s_undo) = settings_undo {
                    let discard = work_dir.join(unique_token("comp-settings-discard"));
                    atomic_swap_with_hold(&s_undo.settings_dir, &s_undo.displaced_hold, &discard)?;
                    let _ = remove_dir_tree_safe(&discard);
                    let (restored_sha, _, _) = canonical_tree_sha256(&s_undo.settings_dir)?;
                    if restored_sha != s_undo.expected_restore_sha256 {
                        return Err(TransactionError::ChecksumMismatch {
                            expected: s_undo.expected_restore_sha256.clone(),
                            actual: restored_sha,
                        });
                    }
                }
                match &plugin_undo {
                    PluginUndo::RemoveLive => {
                        let discard = work_dir.join(unique_token("comp-install-discard"));
                        fs::rename(&live_dir, &discard).map_err(|e| map_io_err(&live_dir, e))?;
                        remove_dir_tree_safe(&discard)?;
                    }
                    PluginUndo::RestoreFromHold(hold) => {
                        fs::rename(hold, &live_dir).map_err(|e| map_io_err(&live_dir, e))?;
                    }
                    PluginUndo::SwapFromBackup {
                        backup_root,
                        backup_plugin,
                    } => {
                        let discard = work_dir.join(unique_token("comp-update-discard"));
                        atomic_swap_with_hold(&live_dir, backup_plugin, &discard)?;
                        let _ = remove_dir_tree_safe(&discard);
                        let _ = remove_dir_tree_safe(backup_root);
                    }
                    PluginUndo::SwapFromHold(hold) => {
                        let discard = work_dir.join(unique_token("comp-rb-discard"));
                        atomic_swap_with_hold(&live_dir, hold, &discard)?;
                        let _ = remove_dir_tree_safe(&discard);
                    }
                }
                Ok(())
            })();
            match rec_res {
                Ok(()) => cause,
                Err(recovery) => TransactionError::RollbackFailed {
                    cause: cause.to_string(),
                    recovery: recovery.to_string(),
                },
            }
        };

        // Post-swap publication verification before mutating durable state.json.
        let verify_res = (|| -> Result<(), TransactionError> {
            #[cfg(test)]
            {
                let inject = TEST_FAULTS.with(|f| {
                    let mut st = f.borrow_mut();
                    let flag = st.fail_post_swap_verify;
                    st.fail_post_swap_verify = false;
                    flag
                });
                if inject {
                    return Err(TransactionError::ChecksumMismatch {
                        expected: staged_identity.sha256.clone(),
                        actual: "simulated-post-swap-corruption".into(),
                    });
                }
            }
            if self.preview.op != TransactionOp::Uninstall {
                let published = inspect_package_dir(&live_dir)?;
                if published != staged_identity {
                    return Err(TransactionError::ChecksumMismatch {
                        expected: staged_identity.sha256.clone(),
                        actual: published.sha256,
                    });
                }
            }
            if let Some((ref sdir, ref expected_sha)) = expected_published_settings_sha {
                let (actual_sha, _, _) = canonical_tree_sha256(sdir)?;
                if &actual_sha != expected_sha {
                    return Err(TransactionError::ChecksumMismatch {
                        expected: expected_sha.clone(),
                        actual: actual_sha,
                    });
                }
            }
            Ok(())
        })();
        if let Err(err) = verify_res {
            return Err(compensate(err));
        }

        if self.preview.op == TransactionOp::Uninstall {
            state.plugins.remove(&self.preview.plugin_name);
        } else {
            state.plugins.insert(
                self.preview.plugin_name.clone(),
                PluginTransactionRecord {
                    plugin_name: self.preview.plugin_name.clone(),
                    dir_name: self.preview.dir_name.clone(),
                    active: staged_identity.clone(),
                    backup: created_backup.clone(),
                    transition_count,
                    grant_epoch,
                    updated_unix_secs: now_unix_secs(),
                },
            );
        }

        if let Err(err) = save_state_atomic(&self.store.staging_root, &state) {
            return Err(compensate(err));
        }

        // Durable commit succeeded: remove displaced work holds and superseded backups.
        if let Some(s_undo) = settings_undo {
            let _ = remove_dir_tree_safe(&s_undo.displaced_hold);
        }
        if let Some(displaced) = displaced_cleanup {
            let _ = remove_dir_tree_safe(&displaced);
        }
        if let Some(old_id) = superseded_backup_id {
            let keep = created_backup
                .as_ref()
                .is_some_and(|b| b.backup_id == old_id);
            if !keep {
                let _ = remove_dir_tree_safe(&backups_dir.join(old_id));
            }
        }

        tracing::info!(
            op = ?self.preview.op,
            plugin = %self.preview.plugin_name,
            version = %staged_identity.version,
            transition_count,
            grant_epoch,
            "plugin transaction committed"
        );

        Ok(TransactionCommit {
            op: self.preview.op,
            plugin_name: self.preview.plugin_name.clone(),
            dir_name: self.preview.dir_name.clone(),
            active: staged_identity,
            backup: created_backup,
            transition_count,
            grant_epoch,
        })
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256 (zero external crate dependencies)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256Hasher {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((input.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let block: &[u8; 64] = input[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    hex_lower(&h.finalize())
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

#[cfg(test)]
mod tests {
    use super::*;

    struct TempSandbox {
        root: PathBuf,
    }

    impl TempSandbox {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "aurora-plugin-tx-{label}-{}",
                unique_token("box")
            ));
            fs::create_dir_all(root.join("plugins")).unwrap();
            fs::create_dir_all(root.join("sources")).unwrap();
            fs::create_dir_all(root.join("settings")).unwrap();
            Self { root }
        }

        fn store(&self) -> TransactionStore {
            TransactionStore::for_homebrew(&self.root).unwrap()
        }

        fn settings_dir(&self) -> PathBuf {
            self.root.join("settings")
        }

        fn source_dir(&self, name: &str) -> PathBuf {
            self.root.join("sources").join(name)
        }
    }

    impl Drop for TempSandbox {
        fn drop(&mut self) {
            let _ = clear_readonly_recursive(&self.root);
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct FaultGuard;

    impl FaultGuard {
        fn set(configure: impl FnOnce(&mut TestFaultState)) -> Self {
            TEST_FAULTS.with(|f| {
                let mut st = f.borrow_mut();
                *st = TestFaultState::default();
                configure(&mut st);
            });
            Self
        }
    }

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            TEST_FAULTS.with(|f| *f.borrow_mut() = TestFaultState::default());
        }
    }

    fn clear_readonly_recursive(path: &Path) -> io::Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => return Ok(()),
        };
        if is_symlink_or_reparse(&meta) {
            let _ = fs::remove_dir(path).or_else(|_| fs::remove_file(path));
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if meta.is_dir() { 0o755 } else { 0o644 };
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        }
        #[cfg(not(unix))]
        {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(path) {
                for entry in rd.flatten() {
                    let _ = clear_readonly_recursive(&entry.path());
                }
            }
        }
        Ok(())
    }

    fn set_dir_readonly(path: &Path, readonly: bool) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if readonly { 0o555 } else { 0o755 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_readonly(readonly);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    fn write_decky_plugin(
        dir: &Path,
        name: &str,
        version: &str,
        api_version: u32,
        flags: &[&str],
    ) {
        fs::create_dir_all(dir.join("dist")).unwrap();
        let manifest = serde_json::json!({
            "name": name,
            "author": "Aurora QA",
            "api_version": api_version,
            "flags": flags,
            "publish": { "tags": ["upscaler"] }
        });
        let package = serde_json::json!({
            "name": name.to_ascii_lowercase().replace(' ', "-"),
            "version": version,
            "private": true
        });
        fs::write(
            dir.join("plugin.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_vec_pretty(&package).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("main.py"),
            format!("# {name} backend {version}\nVERSION = {version:?}\n"),
        )
        .unwrap();
        fs::write(
            dir.join("dist").join("index.js"),
            format!("export const NAME = {name:?}; export const VERSION = {version:?};\n"),
        )
        .unwrap();
    }

    fn seed_vela_v1_settings(dir: &Path) {
        fs::create_dir_all(dir.join("live")).unwrap();
        fs::create_dir_all(dir.join("gamecfg")).unwrap();
        fs::write(
            dir.join("ui_settings.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": 1,
                "paused_all": true,
                "npu_power_mode": "perf",
                "telemetry_hz": 120
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("live").join("553420.json"),
            br#"{"appid":553420,"model":"cunny_hq","in_res":"720p","npuexact":1}"#,
        )
        .unwrap();
        fs::write(
            dir.join("live").join("3447040.json"),
            br#"{"appid":3447040,"model":"fsr4fast","npu":2,"fastgrid":810}"#,
        )
        .unwrap();
        fs::write(
            dir.join("gamecfg").join("npusr.ini"),
            b"[553420]\nsr=cunny_hq\nin_res=720p\n",
        )
        .unwrap();
    }

    fn migrate_vela_v1_to_v2(settings_dir: &Path) -> Result<(), String> {
        let ui_path = settings_dir.join("ui_settings.json");
        let raw = fs::read(&ui_path).map_err(|e| format!("read ui_settings.json: {e}"))?;
        let mut val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| format!("parse ui_settings.json: {e}"))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| "ui_settings.json is not an object".to_owned())?;
        if obj.get("schema_version").and_then(|v| v.as_u64()) == Some(2) {
            return Ok(());
        }
        obj.insert("schema_version".into(), serde_json::json!(2));
        obj.insert("migrated_from_version".into(), serde_json::json!("0.25.1"));
        fs::write(&ui_path, serde_json::to_vec_pretty(&val).unwrap())
            .map_err(|e| format!("write migrated ui_settings.json: {e}"))?;
        Ok(())
    }

    fn snapshot_exact_bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for entry in fs::read_dir(cur).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
        let mut map = BTreeMap::new();
        walk(dir, dir, &mut map);
        map
    }

    fn assert_work_dir_empty(store: &TransactionStore) {
        let work = store.work_dir();
        if !work.exists() {
            return;
        }
        let leftover: Vec<_> = fs::read_dir(&work)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert!(
            leftover.is_empty(),
            "staging work dir must have zero leftover partial artifacts; found: {leftover:?}"
        );
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn p09b06_install_update_lossless_migration_and_p09b08_exact_byte_rollback() {
        let box_env = TempSandbox::new("e2e");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-0.25.1");
        let src_v2 = box_env.source_dir("vela-0.32.1");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        write_decky_plugin(&src_v2, "Vela", "0.32.1", 1, &[]);
        seed_vela_v1_settings(&box_env.settings_dir());

        let v1_id = inspect_package_dir(&src_v1).unwrap();
        let v2_id = inspect_package_dir(&src_v2).unwrap();

        // 1. Install Vela 0.25.1 atomically.
        let staged_install = store
            .stage_install(&src_v1, "Vela", Some(&v1_id.sha256))
            .unwrap();
        assert_eq!(staged_install.preview().op, TransactionOp::Install);
        let install_commit = staged_install.commit().unwrap();
        assert_eq!(install_commit.transition_count, 1);
        assert_eq!(install_commit.grant_epoch, 1);
        assert_eq!(install_commit.active.version, "0.25.1");
        assert_work_dir_empty(&store);

        let live_vela = store.plugins_root().join("Vela");
        let baseline_plugin_bytes = snapshot_exact_bytes(&live_vela);
        let baseline_settings_bytes = snapshot_exact_bytes(&box_env.settings_dir());

        // 2. Cancel an update before commit -> ZERO live writes & ZERO staging leftovers.
        let cancelled = store
            .stage_update(&src_v2, "Vela", Some(&v2_id.sha256))
            .unwrap();
        assert_eq!(cancelled.preview().op, TransactionOp::Update);
        assert!(cancelled.preview().will_create_backup);
        cancelled.cancel();
        assert_work_dir_empty(&store);
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin_bytes);
        assert_eq!(
            snapshot_exact_bytes(&box_env.settings_dir()),
            baseline_settings_bytes
        );

        // 3. Commit update 0.25.1 -> 0.32.1 with lossless settings migration v1 -> v2.
        let staged_update = store
            .stage_update(&src_v2, "Vela", Some(&v2_id.sha256))
            .unwrap();
        let update_commit = staged_update
            .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
            .unwrap();
        assert_eq!(update_commit.op, TransactionOp::Update);
        assert_eq!(update_commit.active.version, "0.32.1");
        assert_eq!(update_commit.transition_count, 2);
        assert_eq!(update_commit.grant_epoch, 2);
        let backup = update_commit
            .backup
            .as_ref()
            .expect("update must persist verified backup");
        assert_eq!(backup.identity.version, "0.25.1");
        assert!(backup.settings.is_some());
        assert_work_dir_empty(&store);

        // Verify v2 settings preserved user prefs and per-game configs losslessly.
        let ui_v2: serde_json::Value = serde_json::from_slice(
            &fs::read(box_env.settings_dir().join("ui_settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(ui_v2["schema_version"], 2);
        assert_eq!(ui_v2["paused_all"], true);
        assert_eq!(ui_v2["npu_power_mode"], "perf");
        assert_eq!(ui_v2["telemetry_hz"], 120);
        assert_eq!(ui_v2["migrated_from_version"], "0.25.1");
        assert_eq!(
            fs::read(box_env.settings_dir().join("live/553420.json")).unwrap(),
            baseline_settings_bytes["live/553420.json"]
        );

        // 4. Stale precondition rejected fail-closed before rollback.
        let stale_err = store
            .stage_rollback(
                "Vela",
                Some(ExpectedPrecondition {
                    transition_count: Some(1),
                    grant_epoch: Some(2),
                }),
            )
            .err()
            .expect("stale transition_count must fail");
        assert!(matches!(stale_err, TransactionError::PreconditionChanged(_)));

        // 5. P09b.08 verified rollback restores EXACT pre-update bytes of BOTH plugin AND settings.
        let staged_rb = store
            .stage_rollback(
                "Vela",
                Some(ExpectedPrecondition {
                    transition_count: Some(2),
                    grant_epoch: Some(2),
                }),
            )
            .unwrap();
        let rb_commit = staged_rb
            .commit_with_settings(&box_env.settings_dir(), |_| Ok(()))
            .unwrap();
        assert_eq!(rb_commit.op, TransactionOp::Rollback);
        assert_eq!(rb_commit.active.version, "0.25.1");
        assert_eq!(rb_commit.transition_count, 3);
        assert_eq!(rb_commit.grant_epoch, 3);
        assert!(rb_commit.backup.is_none());
        assert_work_dir_empty(&store);

        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin_bytes);
        assert_eq!(
            snapshot_exact_bytes(&box_env.settings_dir()),
            baseline_settings_bytes
        );

        // Backup is consumed; second rollback fails closed with NoRollbackBackup.
        assert_eq!(
            store.stage_rollback("Vela", None).err(),
            Some(TransactionError::NoRollbackBackup)
        );
    }

    #[test]
    fn p09b06_p09b08_checksum_mismatch_and_tampered_backup_fail_closed() {
        let box_env = TempSandbox::new("checksum");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-v1");
        let src_v2 = box_env.source_dir("vela-v2");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        write_decky_plugin(&src_v2, "Vela", "0.32.1", 1, &[]);
        seed_vela_v1_settings(&box_env.settings_dir());

        store.stage_install(&src_v1, "Vela", None).unwrap().commit().unwrap();
        let live_vela = store.plugins_root().join("Vela");
        let before_v1 = snapshot_exact_bytes(&live_vela);

        // 1. Wrong expected SHA-256 on update fails before touching live or state.
        let bad_sha = "0".repeat(64);
        let err = store
            .stage_update(&src_v2, "Vela", Some(&bad_sha))
            .err()
            .expect("mismatched checksum must fail");
        assert!(matches!(err, TransactionError::ChecksumMismatch { .. }));
        assert_eq!(snapshot_exact_bytes(&live_vela), before_v1);
        assert_work_dir_empty(&store);

        // Perform legitimate update with settings backup.
        let up = store
            .stage_update(&src_v2, "Vela", None)
            .unwrap()
            .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
            .unwrap();
        let bak_id = up.backup.unwrap().backup_id;
        let v2_plugin_bytes = snapshot_exact_bytes(&live_vela);
        let v2_settings_bytes = snapshot_exact_bytes(&box_env.settings_dir());

        // 2. Tamper backup plugin file -> rollback fails with ChecksumMismatch, live untouched.
        let bak_main = store.backups_dir().join(&bak_id).join("plugin").join("main.py");
        let orig_bak_main = fs::read(&bak_main).unwrap();
        fs::write(&bak_main, b"# tampered\n").unwrap();
        assert!(matches!(
            store.stage_rollback("Vela", None).err(),
            Some(TransactionError::ChecksumMismatch { .. })
        ));
        assert_eq!(snapshot_exact_bytes(&live_vela), v2_plugin_bytes);
        assert_work_dir_empty(&store);
        fs::write(&bak_main, &orig_bak_main).unwrap();

        // 3. Tamper backup settings file -> rollback fails with ChecksumMismatch, live untouched.
        let bak_ui = store
            .backups_dir()
            .join(&bak_id)
            .join("settings")
            .join("ui_settings.json");
        fs::write(&bak_ui, b"{\"tampered\":true}\n").unwrap();
        assert!(matches!(
            store.stage_rollback("Vela", None).err(),
            Some(TransactionError::ChecksumMismatch { .. })
        ));
        assert_eq!(snapshot_exact_bytes(&live_vela), v2_plugin_bytes);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), v2_settings_bytes);
        assert_work_dir_empty(&store);

        // 4. Delete backup directory -> BackupMissing.
        fs::remove_dir_all(store.backups_dir().join(&bak_id)).unwrap();
        assert_eq!(
            store.stage_rollback("Vela", None).err(),
            Some(TransactionError::BackupMissing)
        );

        // 5. Corrupt state.json -> StateCorrupt without touching live plugin.
        let state_path = store.staging_root().join(STATE_FILE);
        let saved_state_bytes = fs::read(&state_path).unwrap();
        fs::write(&state_path, b"{corrupt-state").unwrap();
        assert!(matches!(
            store.stage_rollback("Vela", None).err(),
            Some(TransactionError::StateCorrupt(_))
        ));
        assert_eq!(snapshot_exact_bytes(&live_vela), v2_plugin_bytes);
        fs::write(&state_path, &saved_state_bytes).unwrap();
    }

    #[test]
    fn p09b06_permission_error_and_interrupted_copy_leave_zero_partial_state() {
        let box_env = TempSandbox::new("perm-copy");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-v1");
        let src_v2 = box_env.source_dir("vela-v2");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        write_decky_plugin(&src_v2, "Vela", "0.32.1", 1, &[]);

        store.stage_install(&src_v1, "Vela", None).unwrap().commit().unwrap();
        let live_vela = store.plugins_root().join("Vela");
        let baseline_bytes = snapshot_exact_bytes(&live_vela);
        let baseline_state = store.load_state().unwrap();

        // 1. Permission error: read-only live plugin directory rejected before mutation.
        set_dir_readonly(&live_vela, true);
        let perm_err = store
            .stage_update(&src_v2, "Vela", None)
            .err()
            .expect("read-only live plugin dir must fail");
        set_dir_readonly(&live_vela, false);
        assert!(
            matches!(perm_err, TransactionError::PermissionDenied(_)),
            "expected PermissionDenied, got {perm_err:?}"
        );
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_bytes);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);

        // 2. Interrupted copy midway through staging candidate files.
        let copy_err = {
            let _fault = FaultGuard::set(|f| {
                f.fail_copy_after_files = Some(2);
            });
            store.stage_update(&src_v2, "Vela", None).err()
        };
        assert!(
            matches!(copy_err, Some(TransactionError::InterruptedCopy(_))),
            "expected InterruptedCopy, got {copy_err:?}"
        );
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_bytes);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
    }

    #[test]
    fn p09b06_invalid_plugin_json_and_npu_redline_rejected_without_mutation() {
        let box_env = TempSandbox::new("manifest");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-v1");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        store.stage_install(&src_v1, "Vela", None).unwrap().commit().unwrap();
        let live_vela = store.plugins_root().join("Vela");
        let baseline_bytes = snapshot_exact_bytes(&live_vela);
        let baseline_state = store.load_state().unwrap();

        // 1. Corrupt plugin.json syntax.
        let bad_json = box_env.source_dir("bad-json");
        write_decky_plugin(&bad_json, "Vela", "0.32.1", 1, &[]);
        fs::write(bad_json.join("plugin.json"), b"{not valid json").unwrap();
        assert!(matches!(
            store.stage_update(&bad_json, "Vela", None).err(),
            Some(TransactionError::InvalidManifest(_))
        ));

        // 2. Unsupported api_version (99).
        let bad_api = box_env.source_dir("bad-api");
        write_decky_plugin(&bad_api, "Vela", "0.32.1", 99, &[]);
        assert!(matches!(
            store.stage_update(&bad_api, "Vela", None).err(),
            Some(TransactionError::InvalidManifest(_))
        ));

        // 3. Missing dist/index.js.
        let no_dist = box_env.source_dir("no-dist");
        write_decky_plugin(&no_dist, "Vela", "0.32.1", 1, &[]);
        fs::remove_file(no_dist.join("dist/index.js")).unwrap();
        assert!(matches!(
            store.stage_update(&no_dist, "Vela", None).err(),
            Some(TransactionError::InvalidManifest(_))
        ));

        // 4. Empty dist/index.js.
        let empty_dist = box_env.source_dir("empty-dist");
        write_decky_plugin(&empty_dist, "Vela", "0.32.1", 1, &[]);
        fs::write(empty_dist.join("dist/index.js"), b"   \n\t").unwrap();
        assert!(matches!(
            store.stage_update(&empty_dist, "Vela", None).err(),
            Some(TransactionError::InvalidManifest(_))
        ));

        // 5. Plugin identity mismatch trying to overwrite Vela with another plugin.
        let wrong_plugin = box_env.source_dir("wrong-plugin");
        write_decky_plugin(&wrong_plugin, "DifferentPlugin", "1.0.0", 1, &[]);
        assert!(matches!(
            store.stage_update(&wrong_plugin, "Vela", None).err(),
            Some(TransactionError::PluginIdentityMismatch { .. })
        ));

        // 6. Odin3 NPU Power permanently read-only locked across install/update/rollback/uninstall.
        let npu_src = box_env.source_dir("npu-src");
        write_decky_plugin(&npu_src, "Odin3 NPU Power", "0.2.0", 1, &[]);
        assert_eq!(
            store.stage_install(&npu_src, "Odin3NpuPower", None).err(),
            Some(TransactionError::ReadOnlyLocked)
        );
        assert_eq!(
            store.stage_rollback("Odin3 NPU Power", None).err(),
            Some(TransactionError::ReadOnlyLocked)
        );
        assert_eq!(
            store.stage_uninstall("Odin3 NPU Power").err(),
            Some(TransactionError::ReadOnlyLocked)
        );
        // Non-NPU substrings like InputPlumber remain unlocked.
        assert!(!is_npu_locked("InputPlumber"));
        assert!(!is_npu_locked("unpublish"));
        assert!(is_npu_locked("Odin3 NPU Power"));
        assert!(is_npu_locked("Odin3NpuPower"));

        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_bytes);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
    }

    #[test]
    fn p09b06_p09b08_compensating_rollback_on_migration_swap_verify_and_state_save_failures() {
        let box_env = TempSandbox::new("compensate");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-v1");
        let src_v2 = box_env.source_dir("vela-v2");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        write_decky_plugin(&src_v2, "Vela", "0.32.1", 1, &[]);
        seed_vela_v1_settings(&box_env.settings_dir());

        store.stage_install(&src_v1, "Vela", None).unwrap().commit().unwrap();
        let live_vela = store.plugins_root().join("Vela");
        let baseline_plugin = snapshot_exact_bytes(&live_vela);
        let baseline_settings = snapshot_exact_bytes(&box_env.settings_dir());
        let baseline_state = store.load_state().unwrap();

        // Case A: Migration fails midway after mutating staged settings -> zero live mutation!
        let mig_err = store
            .stage_update(&src_v2, "Vela", None)
            .unwrap()
            .commit_with_settings(&box_env.settings_dir(), |staged_settings| {
                fs::write(staged_settings.join("ui_settings.json"), b"{partial").unwrap();
                Err("simulated mid-migration crash".into())
            })
            .err()
            .expect("migration error must abort commit");
        assert!(matches!(mig_err, TransactionError::MigrationFailed(_)));
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), baseline_settings);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
        assert_eq!(fs::read_dir(store.backups_dir()).unwrap().count(), 0);

        // Case B: Second rename during atomic swap fails -> hold dir restored to live!
        let swap_err = {
            let _fault = FaultGuard::set(|f| f.fail_rename_to_live = true);
            store
                .stage_update(&src_v2, "Vela", None)
                .unwrap()
                .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
                .err()
        };
        assert!(matches!(swap_err, Some(TransactionError::PermissionDenied(_))));
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), baseline_settings);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
        assert_eq!(fs::read_dir(store.backups_dir()).unwrap().count(), 0);

        // Case C: Post-swap verification fails -> compensating rollback restores plugin & settings!
        let verify_err = {
            let _fault = FaultGuard::set(|f| f.fail_post_swap_verify = true);
            store
                .stage_update(&src_v2, "Vela", None)
                .unwrap()
                .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
                .err()
        };
        assert!(matches!(verify_err, Some(TransactionError::ChecksumMismatch { .. })));
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), baseline_settings);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
        assert_eq!(fs::read_dir(store.backups_dir()).unwrap().count(), 0);

        // Case D: state.json commit fails after live swap -> compensating rollback restores exact bytes!
        let save_err = {
            let _fault = FaultGuard::set(|f| f.fail_state_save = true);
            store
                .stage_update(&src_v2, "Vela", None)
                .unwrap()
                .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
                .err()
        };
        assert!(matches!(save_err, Some(TransactionError::PermissionDenied(_))));
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), baseline_settings);
        assert_eq!(store.load_state().unwrap(), baseline_state);
        assert_work_dir_empty(&store);
        assert_eq!(fs::read_dir(store.backups_dir()).unwrap().count(), 0);

        // Now succeed cleanly, then inject state.json save failure DURING rollback!
        store
            .stage_update(&src_v2, "Vela", None)
            .unwrap()
            .commit_with_settings(&box_env.settings_dir(), migrate_vela_v1_to_v2)
            .unwrap();
        let v2_plugin = snapshot_exact_bytes(&live_vela);
        let v2_settings = snapshot_exact_bytes(&box_env.settings_dir());
        let v2_state = store.load_state().unwrap();

        let rb_save_err = {
            let _fault = FaultGuard::set(|f| f.fail_state_save = true);
            store
                .stage_rollback("Vela", None)
                .unwrap()
                .commit_with_settings(&box_env.settings_dir(), |_| Ok(()))
                .err()
        };
        assert!(matches!(rb_save_err, Some(TransactionError::PermissionDenied(_))));
        assert_eq!(snapshot_exact_bytes(&live_vela), v2_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), v2_settings);
        assert_eq!(store.load_state().unwrap(), v2_state);
        assert_work_dir_empty(&store);

        // Retry rollback succeeds and restores exact 0.25.1 + v1 settings.
        store
            .stage_rollback("Vela", None)
            .unwrap()
            .commit_with_settings(&box_env.settings_dir(), |_| Ok(()))
            .unwrap();
        assert_eq!(snapshot_exact_bytes(&live_vela), baseline_plugin);
        assert_eq!(snapshot_exact_bytes(&box_env.settings_dir()), baseline_settings);
        assert_work_dir_empty(&store);
    }

    #[test]
    fn p09b06_strict_path_traversal_and_symlink_or_reparse_rejection() {
        let box_env = TempSandbox::new("traversal");
        let store = box_env.store();

        // Overlapping staging_root and plugins_root must be rejected (both direct
        // non-existent child and lexical `..` alias).
        assert!(matches!(
            TransactionStore::new(
                box_env.root.join("plugins"),
                box_env.root.join("plugins").join(".stage")
            ),
            Err(TransactionError::PathTraversal(_))
        ));
        assert!(matches!(
            TransactionStore::new(
                box_env.root.join("plugins"),
                box_env.root.join("plugins").join("sub").join("..").join(".stage")
            ),
            Err(TransactionError::PathTraversal(_))
        ));

        // Unsafe dir_name patterns.
        let src_v1 = box_env.source_dir("legit");
        write_decky_plugin(&src_v1, "SafePlug", "1.0.0", 1, &[]);
        for bad_dir in [
            "",
            ".",
            "..",
            ".hidden",
            "../escape",
            "..\\escape",
            "a/b",
            "a\\b",
            "C:evil",
            "bad\0name",
            "bad\nname",
            "trailing.",
            "trailing ",
        ] {
            assert!(
                matches!(
                    store.stage_install(&src_v1, bad_dir, None).err(),
                    Some(TransactionError::PathTraversal(_))
                ),
                "bad dir_name {bad_dir:?} must fail with PathTraversal"
            );
        }

        // Unsafe relative paths in staged entries.
        let valid_manifest = br#"{"name":"SafePlug","api_version":1,"flags":[]}"#;
        let valid_pkg = br#"{"version":"1.0.0"}"#;
        let valid_js = b"export const OK = true;\n";
        for bad_rel in [
            "../escape.txt",
            "dist/../../escape.txt",
            "..\\escape.txt",
            "dist\\index.js",
            "/etc/passwd",
            "C:/Windows/evil.dll",
            "sub/./file.txt",
            "sub//file.txt",
            "bad\0file.txt",
            "bad\nfile.txt",
            "trailing./file.txt",
            "file.txt.",
        ] {
            let entries: &[(&str, &[u8])] = &[
                ("plugin.json", valid_manifest),
                ("package.json", valid_pkg),
                ("dist/index.js", valid_js),
                (bad_rel, b"pwn"),
            ];
            let err = store
                .stage_install_entries(entries, "SafePlug", None)
                .err()
                .unwrap_or_else(|| panic!("bad entry path {bad_rel:?} must fail"));
            assert!(
                matches!(err, TransactionError::PathTraversal(_)),
                "expected PathTraversal for {bad_rel:?}, got {err:?}"
            );
            assert!(!box_env.root.join("escape.txt").exists());
        }

        // Duplicate entry paths rejected.
        let dup_entries: &[(&str, &[u8])] = &[
            ("plugin.json", valid_manifest),
            ("package.json", valid_pkg),
            ("dist/index.js", valid_js),
            ("dist/index.js", valid_js),
        ];
        assert!(matches!(
            store.stage_install_entries(dup_entries, "SafePlug", None).err(),
            Some(TransactionError::PathTraversal(_))
        ));

        // Legitimate entry staging succeeds cleanly.
        let good_entries: &[(&str, &[u8])] = &[
            ("plugin.json", valid_manifest),
            ("package.json", valid_pkg),
            ("dist/index.js", valid_js),
        ];
        let commit = store
            .stage_install_entries(good_entries, "SafePlug", None)
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(commit.active.name, "SafePlug");
        let live_safe = store.plugins_root().join("SafePlug");
        let v1_safe_bytes = snapshot_exact_bytes(&live_safe);

        // stage_update_entries rejects traversal without mutating live, and commits clean updates.
        let bad_update_entries: &[(&str, &[u8])] = &[
            ("plugin.json", valid_manifest),
            ("package.json", br#"{"version":"1.1.0"}"#),
            ("dist/index.js", b"export const OK = 2;\n"),
            ("../escape-update.txt", b"nope"),
        ];
        assert!(matches!(
            store
                .stage_update_entries(bad_update_entries, "SafePlug", None)
                .err(),
            Some(TransactionError::PathTraversal(_))
        ));
        assert_eq!(snapshot_exact_bytes(&live_safe), v1_safe_bytes);
        let good_update_entries: &[(&str, &[u8])] = &[
            ("plugin.json", valid_manifest),
            ("package.json", br#"{"version":"1.1.0"}"#),
            ("dist/index.js", b"export const OK = 2;\n"),
        ];
        let up_commit = store
            .stage_update_entries(good_update_entries, "SafePlug", None)
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(up_commit.active.version, "1.1.0");
        assert_work_dir_empty(&store);

        // Symlink (Unix) and NTFS Junction (Windows) escapes inside source tree rejected.
        let outside = box_env.root.join("outside-secret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"top-secret").unwrap();

        #[cfg(unix)]
        {
            let sym_src = box_env.source_dir("sym-src");
            write_decky_plugin(&sym_src, "SymPlug", "1.0.0", 1, &[]);
            std::os::unix::fs::symlink(outside.join("secret.txt"), sym_src.join("leak.txt"))
                .unwrap();
            assert!(matches!(
                store.stage_install(&sym_src, "SymPlug", None).err(),
                Some(TransactionError::UnsafeFileType(_))
            ));
        }

        #[cfg(windows)]
        {
            let junc_src = box_env.source_dir("junc-src");
            write_decky_plugin(&junc_src, "JuncPlug", "1.0.0", 1, &[]);
            let link_dir = junc_src.join("escaped-dir");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_dir)
                .arg(&outside)
                .output()
                .expect("run cmd mklink /J");
            assert!(
                status.status.success(),
                "mklink /J failed: {}",
                String::from_utf8_lossy(&status.stderr)
            );
            let err = store
                .stage_install(&junc_src, "JuncPlug", None)
                .err()
                .expect("Windows junction inside plugin source must be rejected");
            assert!(
                matches!(err, TransactionError::UnsafeFileType(_)),
                "expected UnsafeFileType for junction, got {err:?}"
            );
            let _ = fs::remove_dir(&link_dir);
        }

        assert_work_dir_empty(&store);
    }

    #[test]
    fn p09b06_uninstall_and_compensating_restore_on_state_save_failure() {
        let box_env = TempSandbox::new("uninstall");
        let store = box_env.store();
        let src_v1 = box_env.source_dir("vela-v1");
        let src_v2 = box_env.source_dir("vela-v2");
        write_decky_plugin(&src_v1, "Vela", "0.25.1", 1, &[]);
        write_decky_plugin(&src_v2, "Vela", "0.32.1", 1, &[]);

        store.stage_install(&src_v1, "Vela", None).unwrap().commit().unwrap();
        store.stage_update(&src_v2, "Vela", None).unwrap().commit().unwrap();
        let live_vela = store.plugins_root().join("Vela");
        let v2_bytes = snapshot_exact_bytes(&live_vela);

        // Failed state.json write during uninstall compensates by restoring live directory intact.
        let err = {
            let _fault = FaultGuard::set(|f| f.fail_state_save = true);
            store.stage_uninstall("Vela").unwrap().commit().err()
        };
        assert!(matches!(err, Some(TransactionError::PermissionDenied(_))));
        assert_eq!(snapshot_exact_bytes(&live_vela), v2_bytes);
        assert_work_dir_empty(&store);

        // Successful uninstall removes live dir, state entry, and superseded backup cleanly.
        let out = store.stage_uninstall("Vela").unwrap().commit().unwrap();
        assert_eq!(out.op, TransactionOp::Uninstall);
        assert!(!live_vela.exists());
        assert!(!store.load_state().unwrap().plugins.contains_key("Vela"));
        assert_eq!(fs::read_dir(store.backups_dir()).unwrap().count(), 0);
        assert_work_dir_empty(&store);
    }
}
