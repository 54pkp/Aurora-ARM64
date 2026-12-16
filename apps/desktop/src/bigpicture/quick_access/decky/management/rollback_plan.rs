//! Staged Decky plugin upgrade & automatic atomic rollback coordinator.
//!
//! Security and reliability invariants:
//! - `Odin3 NPU Power` (`0.1.1`) and any NPU-targeting plugin identifier are
//!   unconditionally read-only (`UpgradeError::ProtectedReadOnlyPlugin`).
//! - Staged bundles are verified by canonical SHA-256 digest before any live
//!   directory is mutated; corrupt digests fail closed with zero mutation.
//! - The live plugin directory is snapshotted to a sibling backup path on the
//!   same filesystem before swapping, and atomically rolled back to the exact
//!   previous bundle if post-swap manifest validation or load-health checks
//!   fail.
//! - All other sibling plugins in the plugins directory remain completely
//!   untouched (`D04`).

#![allow(dead_code)]

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Protected handheld power plugin that must remain strictly read-only.
pub(crate) const PROTECTED_PLUGIN_NAME: &str = "Odin3 NPU Power";
/// Protected version of `Odin3 NPU Power`.
pub(crate) const PROTECTED_PLUGIN_VERSION: &str = "0.1.1";

const MAX_MANIFEST_BYTES: u64 = 128 * 1024;
const MAX_WALK_DEPTH: usize = 16;
const MAX_WALK_FILES: usize = 2048;
const DIGEST_DOMAIN: &[u8] = b"aurora.decky.rollback_plan.bundle.v1\0";

/// Lifecycle stage of a staged plugin upgrade transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpgradeStage {
    Planned,
    DigestVerified,
    Snapshotted,
    Swapped,
    Finalized,
    RolledBack,
}

/// Snapshot metadata captured for the existing live plugin prior to swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginSnapshot {
    pub plugin_name: String,
    pub version: Option<String>,
    pub live_path: PathBuf,
    pub backup_path: PathBuf,
    pub digest_sha256: String,
}

/// Verified staged upgrade plan ready for atomic swap and verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpgradePlan {
    pub plugin_name: String,
    pub dir_name: String,
    pub plugins_root: PathBuf,
    pub live_path: PathBuf,
    pub staged_path: PathBuf,
    pub backup_path: PathBuf,
    pub expected_sha256: String,
    pub actual_sha256: String,
    pub stage: UpgradeStage,
    pub snapshot: Option<PluginSnapshot>,
}

/// Final outcome of `verify_and_finalize_or_rollback`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RollbackOutcome {
    Finalized {
        plugin_name: String,
        active_version: String,
        active_digest: String,
        stage: UpgradeStage,
    },
    RolledBack {
        plugin_name: String,
        reason: String,
        restored_snapshot: PluginSnapshot,
        stage: UpgradeStage,
    },
}

/// Errors produced during upgrade planning, verification, or rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpgradeError {
    ProtectedReadOnlyPlugin(String),
    InvalidDirName(String),
    MissingLivePlugin(PathBuf),
    MissingStagedBundle(PathBuf),
    BackupPathAlreadyExists(PathBuf),
    DigestMismatch {
        expected: String,
        actual: String,
    },
    InvalidManifest(String),
    UnsafePath(String),
    RollbackFailed {
        verification_reason: String,
        restore_error: String,
    },
    Io(String),
}

impl fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtectedReadOnlyPlugin(name) => {
                write!(f, "plugin '{name}' is permanently read-only and cannot be modified")
            }
            Self::InvalidDirName(name) => write!(f, "invalid plugin directory name '{name}'"),
            Self::MissingLivePlugin(path) => {
                write!(f, "live plugin directory does not exist: {}", path.display())
            }
            Self::MissingStagedBundle(path) => {
                write!(f, "staged bundle directory does not exist: {}", path.display())
            }
            Self::BackupPathAlreadyExists(path) => {
                write!(f, "sibling backup path already exists: {}", path.display())
            }
            Self::DigestMismatch { expected, actual } => {
                write!(f, "staged bundle SHA-256 mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidManifest(reason) => write!(f, "invalid plugin manifest: {reason}"),
            Self::UnsafePath(reason) => write!(f, "unsafe path encountered: {reason}"),
            Self::RollbackFailed {
                verification_reason,
                restore_error,
            } => write!(
                f,
                "upgrade verification failed ({verification_reason}) and rollback failed ({restore_error})"
            ),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for UpgradeError {}

#[derive(Deserialize)]
struct PluginManifest {
    name: String,
    api_version: Option<u32>,
    version: Option<String>,
}

#[derive(Deserialize)]
struct PackageJson {
    version: String,
}

struct VerifiedManifest {
    name: String,
    version: String,
}

/// Returns `true` if `name` refers to `Odin3 NPU Power` (`0.1.1`) or any
/// NPU-targeting plugin identifier that must remain strictly read-only.
pub(crate) fn is_protected_read_only_plugin(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(PROTECTED_PLUGIN_NAME) || has_npu_token(name)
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

fn ensure_not_protected(candidate: &str) -> Result<(), UpgradeError> {
    if is_protected_read_only_plugin(candidate) {
        return Err(UpgradeError::ProtectedReadOnlyPlugin(candidate.to_owned()));
    }
    Ok(())
}

fn valid_dir_name(dir_name: &str) -> bool {
    if dir_name.is_empty()
        || dir_name.starts_with('.')
        || dir_name.len() > 192
        || dir_name.contains('/')
        || dir_name.contains('\\')
        || dir_name.chars().any(char::is_control)
    {
        return false;
    }
    let mut components = Path::new(dir_name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn valid_label(value: &str) -> bool {
    !value.trim().is_empty()
        && value.trim() == value
        && value.len() <= 192
        && !value.chars().any(char::is_control)
}

fn ensure_real_dir(path: &Path, missing_err: impl FnOnce(PathBuf) -> UpgradeError) -> Result<(), UpgradeError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing_err(path.to_path_buf())),
        Err(e) => return Err(UpgradeError::Io(e.to_string())),
    };
    if meta.file_type().is_symlink() {
        return Err(UpgradeError::UnsafePath(format!(
            "refusing symlink directory {}",
            path.display()
        )));
    }
    if !meta.is_dir() {
        return Err(missing_err(path.to_path_buf()));
    }
    Ok(())
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, UpgradeError> {
    let meta = fs::symlink_metadata(path).map_err(|e| UpgradeError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() {
        return Err(UpgradeError::UnsafePath(format!(
            "refusing symlink file {}",
            path.display()
        )));
    }
    if !meta.is_file() {
        return Err(UpgradeError::UnsafePath(format!(
            "expected regular file at {}",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(UpgradeError::InvalidManifest(format!(
            "file {} exceeds {} byte limit",
            path.display(),
            max_bytes
        )));
    }
    let file = fs::File::open(path).map_err(|e| UpgradeError::Io(e.to_string()))?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut data)
        .map_err(|e| UpgradeError::Io(e.to_string()))?;
    if data.len() as u64 > max_bytes {
        return Err(UpgradeError::InvalidManifest(format!(
            "file {} grew past {} byte limit",
            path.display(),
            max_bytes
        )));
    }
    Ok(data)
}

fn peek_manifest_name(dir: &Path) -> Result<Option<String>, UpgradeError> {
    let manifest_path = dir.join("plugin.json");
    match fs::symlink_metadata(&manifest_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(UpgradeError::Io(e.to_string())),
    }
    let bytes = read_bounded_regular_file(&manifest_path, MAX_MANIFEST_BYTES)?;
    let parsed: Result<PluginManifest, _> = serde_json::from_slice(&bytes);
    Ok(parsed.ok().map(|m| m.name))
}

fn peek_version(dir: &Path) -> Option<String> {
    let pkg_path = dir.join("package.json");
    if let Ok(bytes) = read_bounded_regular_file(&pkg_path, MAX_MANIFEST_BYTES) {
        if let Ok(pkg) = serde_json::from_slice::<PackageJson>(&bytes) {
            if valid_label(&pkg.version) {
                return Some(pkg.version);
            }
        }
    }
    let manifest_path = dir.join("plugin.json");
    let bytes = read_bounded_regular_file(&manifest_path, MAX_MANIFEST_BYTES).ok()?;
    let manifest = serde_json::from_slice::<PluginManifest>(&bytes).ok()?;
    manifest.version.filter(|v| valid_label(v))
}

fn validate_plugin_manifest(dir: &Path, expected_name: &str) -> Result<VerifiedManifest, UpgradeError> {
    let manifest_path = dir.join("plugin.json");
    let manifest_bytes = read_bounded_regular_file(&manifest_path, MAX_MANIFEST_BYTES)
        .map_err(|e| UpgradeError::InvalidManifest(format!("unable to read plugin.json: {e}")))?;
    let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| UpgradeError::InvalidManifest(format!("corrupt plugin.json: {e}")))?;

    if !valid_label(&manifest.name) {
        return Err(UpgradeError::InvalidManifest("plugin.json name is invalid".to_owned()));
    }
    ensure_not_protected(&manifest.name)?;
    if manifest.name != expected_name {
        return Err(UpgradeError::InvalidManifest(format!(
            "plugin.json name '{}' does not match expected '{}'",
            manifest.name, expected_name
        )));
    }
    if manifest.api_version == Some(0) {
        return Err(UpgradeError::InvalidManifest(
            "plugin.json api_version must be >= 1".to_owned(),
        ));
    }

    let version = if let Ok(pkg_bytes) = read_bounded_regular_file(&dir.join("package.json"), MAX_MANIFEST_BYTES) {
        let pkg: PackageJson = serde_json::from_slice(&pkg_bytes)
            .map_err(|e| UpgradeError::InvalidManifest(format!("corrupt package.json: {e}")))?;
        if !valid_label(&pkg.version) {
            return Err(UpgradeError::InvalidManifest("package.json version is invalid".to_owned()));
        }
        pkg.version
    } else if let Some(v) = manifest.version.filter(|v| valid_label(v)) {
        v
    } else {
        return Err(UpgradeError::InvalidManifest(
            "missing valid version in package.json or plugin.json".to_owned(),
        ));
    };

    Ok(VerifiedManifest {
        name: manifest.name,
        version,
    })
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn collect_bundle_files(
    root: &Path,
    rel: &Path,
    depth: usize,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), UpgradeError> {
    if depth > MAX_WALK_DEPTH {
        return Err(UpgradeError::UnsafePath("directory nesting exceeds limit".to_owned()));
    }
    let current = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let entries = fs::read_dir(&current).map_err(|e| UpgradeError::Io(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| UpgradeError::Io(e.to_string()))?;
        let file_name = entry.file_name();
        let name_str = file_name
            .to_str()
            .ok_or_else(|| UpgradeError::UnsafePath("non-UTF-8 path entry in bundle".to_owned()))?;
        let child_rel = if rel.as_os_str().is_empty() {
            PathBuf::from(name_str)
        } else {
            rel.join(name_str)
        };
        let child_abs = entry.path();
        let meta = fs::symlink_metadata(&child_abs).map_err(|e| UpgradeError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(UpgradeError::UnsafePath(format!(
                "symlinks are forbidden in plugin bundles: {}",
                child_rel.display()
            )));
        }
        if meta.is_dir() {
            collect_bundle_files(root, &child_rel, depth + 1, out)?;
        } else if meta.is_file() {
            if out.len() >= MAX_WALK_FILES {
                return Err(UpgradeError::UnsafePath("bundle file count exceeds limit".to_owned()));
            }
            let normalized_key = child_rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.insert(normalized_key, child_abs);
        } else {
            return Err(UpgradeError::UnsafePath(format!(
                "unsupported special file in bundle: {}",
                child_rel.display()
            )));
        }
    }
    Ok(())
}

/// Computes a deterministic canonical SHA-256 digest across every regular file
/// in `bundle_dir` (rejecting symlinks and special files).
pub(crate) fn compute_bundle_sha256(bundle_dir: &Path) -> Result<String, UpgradeError> {
    ensure_real_dir(bundle_dir, UpgradeError::MissingStagedBundle)?;
    let mut files = BTreeMap::new();
    collect_bundle_files(bundle_dir, Path::new(""), 0, &mut files)?;

    let mut hasher = Sha256::new();
    hasher.update(DIGEST_DOMAIN);
    let mut buf = [0u8; 16 * 1024];
    for (rel_key, abs_path) in files {
        let meta = fs::symlink_metadata(&abs_path).map_err(|e| UpgradeError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(UpgradeError::UnsafePath(format!(
                "bundle entry changed type during hashing: {rel_key}"
            )));
        }
        hasher.update((rel_key.len() as u64).to_le_bytes());
        hasher.update(rel_key.as_bytes());
        hasher.update(meta.len().to_le_bytes());

        let mut file = fs::File::open(&abs_path).map_err(|e| UpgradeError::Io(e.to_string()))?;
        loop {
            let n = file.read(&mut buf).map_err(|e| UpgradeError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    }
    Ok(to_lower_hex(&hasher.finalize()))
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize) -> Result<(), UpgradeError> {
    if depth > MAX_WALK_DEPTH {
        return Err(UpgradeError::UnsafePath("directory nesting exceeds limit".to_owned()));
    }
    fs::create_dir(dst).map_err(|e| UpgradeError::Io(e.to_string()))?;
    for entry in fs::read_dir(src).map_err(|e| UpgradeError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| UpgradeError::Io(e.to_string()))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path).map_err(|e| UpgradeError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(UpgradeError::UnsafePath(format!(
                "refusing to copy symlink {}",
                src_path.display()
            )));
        }
        if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| UpgradeError::Io(e.to_string()))?;
        } else {
            return Err(UpgradeError::UnsafePath(format!(
                "refusing to copy special file {}",
                src_path.display()
            )));
        }
    }
    Ok(())
}

fn sibling_backup_path(plugins_root: &Path, dir_name: &str) -> PathBuf {
    plugins_root.join(format!(".{dir_name}.rollback-backup"))
}

fn sibling_swap_path(plugins_root: &Path, dir_name: &str) -> PathBuf {
    plugins_root.join(format!(".{dir_name}.staged-swap"))
}

fn sibling_failed_path(plugins_root: &Path, dir_name: &str) -> PathBuf {
    plugins_root.join(format!(".{dir_name}.failed-upgrade"))
}

/// Plans a staged Decky plugin upgrade after enforcing read-only protection
/// for `Odin3 NPU Power` (`0.1.1`) and verifying the staged bundle's SHA-256
/// digest. Performs zero filesystem mutations.
pub(crate) fn plan_staged_upgrade(
    plugins_root: &Path,
    dir_name: &str,
    plugin_name: &str,
    staged_path: &Path,
    expected_sha256: &str,
) -> Result<UpgradePlan, UpgradeError> {
    ensure_not_protected(plugin_name)?;
    ensure_not_protected(dir_name)?;

    if !valid_dir_name(dir_name) {
        return Err(UpgradeError::InvalidDirName(dir_name.to_owned()));
    }
    ensure_real_dir(plugins_root, UpgradeError::MissingLivePlugin)?;

    let live_path = plugins_root.join(dir_name);
    ensure_real_dir(&live_path, UpgradeError::MissingLivePlugin)?;
    ensure_real_dir(staged_path, UpgradeError::MissingStagedBundle)?;

    if let Some(live_manifest_name) = peek_manifest_name(&live_path)? {
        ensure_not_protected(&live_manifest_name)?;
    }
    if let Some(staged_manifest_name) = peek_manifest_name(staged_path)? {
        ensure_not_protected(&staged_manifest_name)?;
    }

    let expected_norm = expected_sha256.trim().to_ascii_lowercase();
    let actual_sha256 = compute_bundle_sha256(staged_path)?;
    if expected_norm.is_empty() || actual_sha256 != expected_norm {
        return Err(UpgradeError::DigestMismatch {
            expected: expected_norm,
            actual: actual_sha256,
        });
    }

    let backup_path = sibling_backup_path(plugins_root, dir_name);
    if backup_path.exists() {
        return Err(UpgradeError::BackupPathAlreadyExists(backup_path));
    }

    Ok(UpgradePlan {
        plugin_name: plugin_name.to_owned(),
        dir_name: dir_name.to_owned(),
        plugins_root: plugins_root.to_path_buf(),
        live_path,
        staged_path: staged_path.to_path_buf(),
        backup_path,
        expected_sha256: expected_norm,
        actual_sha256,
        stage: UpgradeStage::DigestVerified,
        snapshot: None,
    })
}

/// Executes the staged upgrade:
/// 1. Re-enforces unconditional `Odin3 NPU Power` read-only protection and
///    re-verifies the staged bundle SHA-256 digest before any mutation.
/// 2. Copies the verified staged bundle into a sibling swap directory on the
///    same filesystem and snapshots the live plugin to `plan.backup_path`.
/// 3. Atomically swaps the staged bundle into `plan.live_path`.
/// 4. Validates the post-swap manifest, post-swap digest, and `health_check`.
/// 5. Finalizes (removing the backup) on success, or atomically rolls back to
///    the exact pre-upgrade snapshot on any failure — leaving all sibling
///    plugins in `plan.plugins_root` completely untouched (`D04`).
pub(crate) fn verify_and_finalize_or_rollback<F>(
    plan: &mut UpgradePlan,
    health_check: F,
) -> Result<RollbackOutcome, UpgradeError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    ensure_not_protected(&plan.plugin_name)?;
    ensure_not_protected(&plan.dir_name)?;
    if !valid_dir_name(&plan.dir_name) {
        return Err(UpgradeError::InvalidDirName(plan.dir_name.clone()));
    }

    ensure_real_dir(&plan.live_path, UpgradeError::MissingLivePlugin)?;
    ensure_real_dir(&plan.staged_path, UpgradeError::MissingStagedBundle)?;

    if let Some(live_manifest_name) = peek_manifest_name(&plan.live_path)? {
        ensure_not_protected(&live_manifest_name)?;
    }
    if let Some(staged_manifest_name) = peek_manifest_name(&plan.staged_path)? {
        ensure_not_protected(&staged_manifest_name)?;
    }

    // Re-verify staged digest prior to any mutation to prevent TOCTOU tampering.
    let current_staged_digest = compute_bundle_sha256(&plan.staged_path)?;
    if current_staged_digest != plan.expected_sha256 {
        return Err(UpgradeError::DigestMismatch {
            expected: plan.expected_sha256.clone(),
            actual: current_staged_digest,
        });
    }
    plan.actual_sha256 = current_staged_digest;
    plan.stage = UpgradeStage::DigestVerified;

    if plan.backup_path.exists() {
        return Err(UpgradeError::BackupPathAlreadyExists(plan.backup_path.clone()));
    }

    // Snapshot pre-upgrade live digest & version before touching live_path.
    let previous_digest = compute_bundle_sha256(&plan.live_path)?;
    let previous_version = peek_version(&plan.live_path);

    // Stage into a sibling directory inside plugins_root so the swap rename is
    // guaranteed same-filesystem atomic even when staged_path is on another mount.
    let swap_path = sibling_swap_path(&plan.plugins_root, &plan.dir_name);
    if swap_path.exists() {
        let _ = fs::remove_dir_all(&swap_path);
    }
    if let Err(err) = copy_dir_recursive(&plan.staged_path, &swap_path, 0) {
        let _ = fs::remove_dir_all(&swap_path);
        return Err(err);
    }
    let swap_digest = match compute_bundle_sha256(&swap_path) {
        Ok(d) => d,
        Err(err) => {
            let _ = fs::remove_dir_all(&swap_path);
            return Err(err);
        }
    };
    if swap_digest != plan.expected_sha256 {
        let _ = fs::remove_dir_all(&swap_path);
        return Err(UpgradeError::DigestMismatch {
            expected: plan.expected_sha256.clone(),
            actual: swap_digest,
        });
    }

    // Move live -> backup (atomic same-dir rename).
    if let Err(err) = fs::rename(&plan.live_path, &plan.backup_path) {
        let _ = fs::remove_dir_all(&swap_path);
        return Err(UpgradeError::Io(format!("failed to snapshot live plugin: {err}")));
    }

    let snapshot = PluginSnapshot {
        plugin_name: plan.plugin_name.clone(),
        version: previous_version,
        live_path: plan.live_path.clone(),
        backup_path: plan.backup_path.clone(),
        digest_sha256: previous_digest,
    };
    plan.snapshot = Some(snapshot.clone());
    plan.stage = UpgradeStage::Snapshotted;

    // Move swap -> live (atomic same-dir rename).
    if let Err(swap_err) = fs::rename(&swap_path, &plan.live_path) {
        let _ = fs::remove_dir_all(&swap_path);
        match fs::rename(&plan.backup_path, &plan.live_path) {
            Ok(()) => {
                plan.stage = UpgradeStage::RolledBack;
                return Ok(RollbackOutcome::RolledBack {
                    plugin_name: plan.plugin_name.clone(),
                    reason: format!("failed to swap staged bundle into place: {swap_err}"),
                    restored_snapshot: snapshot,
                    stage: UpgradeStage::RolledBack,
                });
            }
            Err(restore_err) => {
                return Err(UpgradeError::RollbackFailed {
                    verification_reason: format!("swap failed: {swap_err}"),
                    restore_error: restore_err.to_string(),
                });
            }
        }
    }
    plan.stage = UpgradeStage::Swapped;

    // Post-swap validation: manifest, digest, and loader health check.
    let verification_result: Result<(VerifiedManifest, String), String> = (|| {
        let manifest = validate_plugin_manifest(&plan.live_path, &plan.plugin_name)
            .map_err(|e| e.to_string())?;
        let post_digest = compute_bundle_sha256(&plan.live_path).map_err(|e| e.to_string())?;
        if post_digest != plan.expected_sha256 {
            return Err(format!(
                "post-swap digest mismatch: expected {}, got {post_digest}",
                plan.expected_sha256
            ));
        }
        health_check(&plan.live_path)?;
        Ok((manifest, post_digest))
    })();

    match verification_result {
        Ok((manifest, active_digest)) => {
            let _ = fs::remove_dir_all(&plan.backup_path);
            plan.stage = UpgradeStage::Finalized;
            Ok(RollbackOutcome::Finalized {
                plugin_name: manifest.name,
                active_version: manifest.version,
                active_digest,
                stage: UpgradeStage::Finalized,
            })
        }
        Err(reason) => {
            let failed_path = sibling_failed_path(&plan.plugins_root, &plan.dir_name);
            if failed_path.exists() {
                let _ = fs::remove_dir_all(&failed_path);
            }
            if let Err(move_failed_err) = fs::rename(&plan.live_path, &failed_path) {
                return Err(UpgradeError::RollbackFailed {
                    verification_reason: reason,
                    restore_error: format!("failed to move failed upgrade aside: {move_failed_err}"),
                });
            }
            if let Err(restore_err) = fs::rename(&plan.backup_path, &plan.live_path) {
                return Err(UpgradeError::RollbackFailed {
                    verification_reason: reason,
                    restore_error: format!("failed to restore backup snapshot: {restore_err}"),
                });
            }
            let _ = fs::remove_dir_all(&failed_path);

            let restored_digest = compute_bundle_sha256(&plan.live_path).map_err(|e| {
                UpgradeError::RollbackFailed {
                    verification_reason: reason.clone(),
                    restore_error: format!("restored bundle unreadable: {e}"),
                }
            })?;
            if restored_digest != snapshot.digest_sha256 {
                return Err(UpgradeError::RollbackFailed {
                    verification_reason: reason,
                    restore_error: format!(
                        "restored digest mismatch: expected {}, got {restored_digest}",
                        snapshot.digest_sha256
                    ),
                });
            }

            plan.stage = UpgradeStage::RolledBack;
            Ok(RollbackOutcome::RolledBack {
                plugin_name: plan.plugin_name.clone(),
                reason,
                restored_snapshot: snapshot,
                stage: UpgradeStage::RolledBack,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_plugin_bundle(dir: &Path, name: &str, version: &str, payload: &str) {
        fs::create_dir_all(dir.join("dist")).expect("create dist dir");
        let manifest = format!(
            r#"{{"name":"{name}","api_version":2,"author":"Aurora","flags":[]}}"#
        );
        let package = format!(r#"{{"name":"{name}","version":"{version}"}}"#);
        fs::write(dir.join("plugin.json"), manifest).expect("write plugin.json");
        fs::write(dir.join("package.json"), package).expect("write package.json");
        fs::write(dir.join("dist").join("index.js"), payload).expect("write dist/index.js");
    }

    #[test]
    fn happy_path_staged_upgrade_finalizes_and_cleans_backup() {
        let tmp = tempdir().expect("tempdir");
        let plugins_root = tmp.path().join("plugins");
        let staged_root = tmp.path().join("staged");
        fs::create_dir_all(&plugins_root).expect("create plugins root");

        let live_dir = plugins_root.join("CSSLoader");
        let sibling_dir = plugins_root.join("PowerTools");
        let staged_dir = staged_root.join("CSSLoader-v2");

        write_plugin_bundle(&live_dir, "CSSLoader", "1.0.0", "console.log('v1');");
        write_plugin_bundle(&sibling_dir, "PowerTools", "1.4.2", "console.log('sibling');");
        write_plugin_bundle(&staged_dir, "CSSLoader", "2.0.0", "console.log('v2');");

        let sibling_digest_before = compute_bundle_sha256(&sibling_dir).expect("sibling digest");
        let expected_digest = compute_bundle_sha256(&staged_dir).expect("staged digest");

        let mut plan = plan_staged_upgrade(
            &plugins_root,
            "CSSLoader",
            "CSSLoader",
            &staged_dir,
            &expected_digest,
        )
        .expect("plan should succeed");
        assert_eq!(plan.stage, UpgradeStage::DigestVerified);

        let outcome = verify_and_finalize_or_rollback(&mut plan, |live| {
            let js = fs::read_to_string(live.join("dist").join("index.js"))
                .map_err(|e| e.to_string())?;
            if js.contains("v2") {
                Ok(())
            } else {
                Err("unexpected bundle payload".to_owned())
            }
        })
        .expect("upgrade should finalize");

        assert_eq!(
            outcome,
            RollbackOutcome::Finalized {
                plugin_name: "CSSLoader".to_owned(),
                active_version: "2.0.0".to_owned(),
                active_digest: expected_digest.clone(),
                stage: UpgradeStage::Finalized,
            }
        );
        assert_eq!(plan.stage, UpgradeStage::Finalized);
        assert!(!plan.backup_path.exists(), "backup should be removed after finalize");
        assert_eq!(
            compute_bundle_sha256(&live_dir).expect("live digest after upgrade"),
            expected_digest
        );
        assert_eq!(
            compute_bundle_sha256(&sibling_dir).expect("sibling digest after upgrade"),
            sibling_digest_before,
            "sibling plugin must remain completely untouched"
        );
    }

    #[test]
    fn corrupt_digest_is_rejected_with_zero_mutation() {
        let tmp = tempdir().expect("tempdir");
        let plugins_root = tmp.path().join("plugins");
        let staged_root = tmp.path().join("staged");
        fs::create_dir_all(&plugins_root).expect("create plugins root");

        let live_dir = plugins_root.join("CSSLoader");
        let staged_dir = staged_root.join("CSSLoader-corrupt");

        write_plugin_bundle(&live_dir, "CSSLoader", "1.0.0", "console.log('v1');");
        write_plugin_bundle(&staged_dir, "CSSLoader", "2.0.0", "console.log('corrupt');");

        let live_digest_before = compute_bundle_sha256(&live_dir).expect("live digest before");
        let wrong_digest = "0".repeat(64);

        let err = plan_staged_upgrade(
            &plugins_root,
            "CSSLoader",
            "CSSLoader",
            &staged_dir,
            &wrong_digest,
        )
        .expect_err("corrupt digest must be rejected");

        assert!(matches!(err, UpgradeError::DigestMismatch { .. }));
        assert_eq!(
            compute_bundle_sha256(&live_dir).expect("live digest after rejection"),
            live_digest_before,
            "live plugin must not be mutated on digest rejection"
        );
        assert!(
            !sibling_backup_path(&plugins_root, "CSSLoader").exists(),
            "no backup directory should be created on digest rejection"
        );
    }

    #[test]
    fn load_failure_automatically_rolls_back_and_preserves_sibling_plugins() {
        let tmp = tempdir().expect("tempdir");
        let plugins_root = tmp.path().join("plugins");
        let staged_root = tmp.path().join("staged");
        fs::create_dir_all(&plugins_root).expect("create plugins root");

        let live_dir = plugins_root.join("CSSLoader");
        let sibling_a = plugins_root.join("PowerTools");
        let sibling_b = plugins_root.join("Odin3NpuPower");
        let staged_dir = staged_root.join("CSSLoader-broken");

        write_plugin_bundle(&live_dir, "CSSLoader", "1.0.0", "console.log('v1-good');");
        write_plugin_bundle(&sibling_a, "PowerTools", "1.4.2", "console.log('sibling-a');");
        write_plugin_bundle(
            &sibling_b,
            PROTECTED_PLUGIN_NAME,
            PROTECTED_PLUGIN_VERSION,
            "console.log('npu-ro');",
        );
        write_plugin_bundle(&staged_dir, "CSSLoader", "2.0.0-bad", "throw new Error('boom');");

        let live_digest_before = compute_bundle_sha256(&live_dir).expect("live digest before");
        let sibling_a_before = compute_bundle_sha256(&sibling_a).expect("sibling A digest");
        let sibling_b_before = compute_bundle_sha256(&sibling_b).expect("sibling B digest");
        let staged_digest = compute_bundle_sha256(&staged_dir).expect("staged digest");

        let mut plan = plan_staged_upgrade(
            &plugins_root,
            "CSSLoader",
            "CSSLoader",
            &staged_dir,
            &staged_digest,
        )
        .expect("plan should succeed");

        let outcome = verify_and_finalize_or_rollback(&mut plan, |_live| {
            Err("Decky Loader failed to initialize plugin entrypoint".to_owned())
        })
        .expect("rollback should succeed cleanly");

        match outcome {
            RollbackOutcome::RolledBack {
                plugin_name,
                reason,
                restored_snapshot,
                stage,
            } => {
                assert_eq!(plugin_name, "CSSLoader");
                assert!(reason.contains("Decky Loader failed"));
                assert_eq!(restored_snapshot.digest_sha256, live_digest_before);
                assert_eq!(restored_snapshot.version.as_deref(), Some("1.0.0"));
                assert_eq!(stage, UpgradeStage::RolledBack);
            }
            other => panic!("expected RolledBack, got {other:?}"),
        }

        assert_eq!(plan.stage, UpgradeStage::RolledBack);
        assert_eq!(
            compute_bundle_sha256(&live_dir).expect("live digest after rollback"),
            live_digest_before,
            "live plugin must be restored byte-for-byte to the pre-upgrade snapshot"
        );
        assert!(
            !plan.backup_path.exists(),
            "backup path should be moved back to live_path"
        );
        assert_eq!(
            compute_bundle_sha256(&sibling_a).expect("sibling A after rollback"),
            sibling_a_before,
            "sibling plugin A must remain untouched (D04)"
        );
        assert_eq!(
            compute_bundle_sha256(&sibling_b).expect("sibling B after rollback"),
            sibling_b_before,
            "Odin3 NPU Power sibling plugin must remain untouched (D04)"
        );
    }

    #[test]
    fn odin3_npu_power_is_unconditionally_blocked_from_writes() {
        let tmp = tempdir().expect("tempdir");
        let plugins_root = tmp.path().join("plugins");
        let staged_root = tmp.path().join("staged");
        fs::create_dir_all(&plugins_root).expect("create plugins root");

        let live_dir = plugins_root.join("Odin3NpuPower");
        let staged_dir = staged_root.join("Odin3NpuPower-upgrade");

        write_plugin_bundle(
            &live_dir,
            PROTECTED_PLUGIN_NAME,
            PROTECTED_PLUGIN_VERSION,
            "console.log('npu-0.1.1');",
        );
        write_plugin_bundle(
            &staged_dir,
            PROTECTED_PLUGIN_NAME,
            "0.2.0",
            "console.log('npu-0.2.0');",
        );

        let live_digest_before = compute_bundle_sha256(&live_dir).expect("live digest");
        let staged_digest = compute_bundle_sha256(&staged_dir).expect("staged digest");

        let err = plan_staged_upgrade(
            &plugins_root,
            "Odin3NpuPower",
            PROTECTED_PLUGIN_NAME,
            &staged_dir,
            &staged_digest,
        )
        .expect_err("Odin3 NPU Power must be unconditionally read-only");
        assert!(matches!(err, UpgradeError::ProtectedReadOnlyPlugin(_)));

        // Even if caller supplies a benign plugin_name/dir_name alias, manifest
        // inspection must still unconditionally block Odin3 NPU Power.
        let alias_live = plugins_root.join("PowerHelper");
        write_plugin_bundle(
            &alias_live,
            PROTECTED_PLUGIN_NAME,
            PROTECTED_PLUGIN_VERSION,
            "console.log('npu-alias');",
        );
        let alias_err = plan_staged_upgrade(
            &plugins_root,
            "PowerHelper",
            "PowerHelper",
            &staged_dir,
            &staged_digest,
        )
        .expect_err("manifest targeting Odin3 NPU Power must be unconditionally blocked");
        assert!(matches!(alias_err, UpgradeError::ProtectedReadOnlyPlugin(_)));

        // Verify direct call to verify_and_finalize_or_rollback also blocks unconditionally.
        let mut forged_plan = UpgradePlan {
            plugin_name: PROTECTED_PLUGIN_NAME.to_owned(),
            dir_name: "Odin3NpuPower".to_owned(),
            plugins_root: plugins_root.clone(),
            live_path: live_dir.clone(),
            staged_path: staged_dir,
            backup_path: sibling_backup_path(&plugins_root, "Odin3NpuPower"),
            expected_sha256: staged_digest.clone(),
            actual_sha256: staged_digest,
            stage: UpgradeStage::DigestVerified,
            snapshot: None,
        };
        let commit_err = verify_and_finalize_or_rollback(&mut forged_plan, |_| Ok(()))
            .expect_err("commit must also block Odin3 NPU Power unconditionally");
        assert!(matches!(commit_err, UpgradeError::ProtectedReadOnlyPlugin(_)));

        assert_eq!(
            compute_bundle_sha256(&live_dir).expect("live digest after block"),
            live_digest_before,
            "Odin3 NPU Power 0.1.1 must remain completely unmodified"
        );
    }
}
