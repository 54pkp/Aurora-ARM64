//! Saved logins ("remember me").
//!
//! The account list (name, Steam ID, display name, avatar) is a file in the
//! user's config folder, readable only by them. The credentials — the refresh
//! token and Steam Guard data — are stored in the OS credential store
//! (Secret Service / GNOME Keyring / KWallet on Linux, Credential Manager on
//! Windows, Keychain on macOS), encrypted and locked with the user's login.
//!
//! On headless or minimal Linux systems without a running Secret Service
//! daemon, credentials gracefully fall back to a `0600` file
//! (`credentials.json`) inside the `0700` config directory. Outside Game Mode,
//! the first credential read tries to migrate that file to the OS store.
//! Legacy tokens stored inline in `accounts.json` are also migrated
//! automatically on first load.

use model::SteamId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", test)))]
mod qa_transfers;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static QA_TRANSFERS: std::sync::OnceLock<qa_transfers::Scope> = std::sync::OnceLock::new();

/// Called only for explicit queue isolation, before opening a client.
/// The GUI passes its validated, still-open Odin QA persistence file.
pub fn begin_qa_transfers(
    seed: Option<&std::fs::File>,
    transfers: Option<&std::ffi::OsStr>,
    cloud: Option<&std::ffi::OsStr>,
    private_play: Option<&std::ffi::OsStr>,
) -> std::io::Result<()> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let invalid = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        if preview_root().is_some()
            || std::env::var_os("AURORA_ODIN_SESSION").as_deref() != Some(std::ffi::OsStr::new("1"))
            || !std::env::var_os("AURORA_QA_STATE_FILE").is_some_and(|v| !v.is_empty())
        {
            return Err(invalid());
        }
        let path = std::env::var_os("AURORA_PERSISTENCE_PATH").ok_or_else(invalid)?;
        let steam = std::env::var_os("STEAM_ROOT");
        let seed = seed.ok_or_else(invalid)?;
        let scope = qa_transfers::Scope::select(seed, &path, transfers, cloud, steam.as_deref())?
            .with_play(private_play, seed, Path::new(&path))?;
        QA_TRANSFERS.set(scope).map_err(|_| invalid())
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (seed, transfers, cloud, private_play);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Both modes suppress cloud requests and protect account removal.
pub fn qa_transfers_active() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { QA_TRANSFERS.get().is_some() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

/// Remains true if a path later becomes invalid. Never downgrade to ordinary play.
pub(crate) fn qa_play_active() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { QA_TRANSFERS.get().is_some_and(qa_transfers::Scope::play_active) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

/// Absolute path for the selected child process. Call again before use.
/// Propagate errors. Only Ok(None) permits the non-private path.
pub(crate) fn qa_play_root(app_id: u32) -> std::io::Result<Option<PathBuf>> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(scope) = QA_TRANSFERS.get() {
        return scope.play_root(app_id);
    }
    let _ = app_id;
    Ok(None)
}

/// Private parent preferences are bound to the same admitted AppID and
/// validated generation as the child. An invalid scope is never a disk route.
pub(crate) fn qa_play_runtime(
    app_id: u32,
) -> std::io::Result<&'static std::sync::Mutex<crate::runtime_config::RuntimeFile>> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(scope) = QA_TRANSFERS.get() {
        return scope.play_runtime(app_id);
    }
    let _ = app_id;
    Err(std::io::ErrorKind::PermissionDenied.into())
}

pub(crate) fn qa_transfer_dir() -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { QA_TRANSFERS.get().and_then(qa_transfers::Scope::download_queue_dir) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { None }
}

pub(crate) fn qa_cloud_dir() -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { QA_TRANSFERS.get().map(qa_transfers::Scope::root) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { None }
}

// Only Cloud without private Play keeps the normal Saved queue in a QA scope.
pub(crate) fn read_transfer(path: PathBuf) -> std::io::Result<Vec<u8>> {
    if qa_transfer_dir().is_some() {
        return read_scoped(path);
    }
    std::fs::read(path)
}

pub(crate) fn write_transfer(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if qa_transfer_dir().is_some() {
        return write_scoped(path, bytes);
    }
    write_private(path, bytes)
}

// Always constrain pending saves and hold markers to the pinned directory
// whenever either isolation mode was requested. Never retry outside it.
pub(crate) fn read_scoped(path: PathBuf) -> std::io::Result<Vec<u8>> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(scope) = QA_TRANSFERS.get() {
        return scope.read(&path);
    }
    std::fs::read(path)
}

pub(crate) fn write_scoped(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(scope) = QA_TRANSFERS.get() {
        scope.check_write(path)?;
        return write_in_private_dir(&scope.root(), path, bytes);
    }
    write_private(path, bytes)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SavedAccount {
    pub account_name: String,
    pub steam_id: SteamId,
    #[serde(default)]
    pub persona_name: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// From the credential store ([`credentials`]); empty from [`load`] and
    /// [`find`]. Read from old plaintext files only to move it out of them.
    #[serde(default, skip_serializing)]
    pub refresh_token: String,
    /// Like `refresh_token`.
    #[serde(default, skip_serializing)]
    pub guard_data: Option<String>,
}

impl std::fmt::Debug for SavedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedAccount")
            .field("account_name", &self.account_name)
            .field("steam_id", &self.steam_id)
            .field("persona_name", &self.persona_name)
            .field("avatar_hash", &self.avatar_hash)
            .field("refresh_token", &"[REDACTED]")
            .field("guard_data", &self.guard_data.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[cfg(any(not(test), unix))]
fn fallback_config_dir() -> PathBuf {
    #[cfg(unix)]
    {
        // SAFETY: `getuid()` has no preconditions and never fails.
        let uid = unsafe { libc::getuid() };
        PathBuf::from(format!("/tmp/steaminrust-{uid}"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("SteamInRust"))
            .unwrap_or_else(|| std::env::temp_dir().join("SteamInRust"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::env::temp_dir().join("SteamInRust")
    }
}

#[cfg(not(test))]
fn fallback_local_data_dir() -> PathBuf {
    fallback_config_dir().join("data")
}

#[cfg(not(test))]
fn select_config_path(primary: Option<PathBuf>) -> PathBuf {
    primary.filter(|p| !p.as_os_str().is_empty() && p != Path::new(".")).unwrap_or_else(fallback_config_dir)
}

#[cfg(not(test))]
fn resolve_config_dir(primary: Option<PathBuf>) -> PathBuf {
    let dir = select_config_path(primary);
    let _ = ensure_private_dir_at(&dir, None);
    dir
}

#[cfg(not(test))]
fn resolve_local_data_dir(primary: Option<PathBuf>) -> PathBuf {
    let dir = select_local_data_path(primary);
    let _ = ensure_private_dir_at(&dir, None);
    dir
}

#[cfg(not(test))]
fn select_local_data_path(primary: Option<PathBuf>) -> PathBuf {
    primary.filter(|p| !p.as_os_str().is_empty() && p != Path::new(".")).unwrap_or_else(fallback_local_data_dir)
}

/// Same backup destination as local_data_dir(), without creating its data child
/// or changing permissions. Managed previews and test profiles cannot fall back
/// to the signed-in user's actual storage.
pub(crate) fn local_data_dir_for_read() -> PathBuf {
    if let Some(root) = preview_root() { return root.join("data"); }
    #[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
    if windows_test_profile_active() { return test_profile_root().join("data"); }
    #[cfg(test)]
    { test_profile_root().join("data") }
    #[cfg(not(test))]
    { select_local_data_path(directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
        .map(|d| d.data_local_dir().to_path_buf())) }
}

// The desktop test binary depends on a normal client library: cfg(test) does
// not propagate. Only the dedicated Windows debug feature AND an explicit
// process marker activate its disposable profile. A malformed marker fails
// closed; it is never interpreted as a path or as permission to use real data.
#[cfg(any(test, all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
fn windows_test_profile_marker(marker: Option<&std::ffi::OsStr>) -> Result<bool, &'static str> {
    match marker {
        None => Ok(false),
        Some(value) if value == std::ffi::OsStr::new("1") => Ok(true),
        Some(_) => Err("AURORA_WINDOWS_TEST_PROFILE must be exactly 1 or unset"),
    }
}

#[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
fn windows_test_profile_active() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        windows_test_profile_marker(std::env::var_os("AURORA_WINDOWS_TEST_PROFILE").as_deref())
            .expect("invalid managed Windows test profile marker")
    })
}

// Unit and explicitly managed Windows tests must never resolve a normal account's config/data directories.
// Keep one uniquely created directory for this whole libtest process (not a
// thread-local root). A static retains the TempDir guard for every test; no
// explicit cleanup of this root or any prior process's files is attempted.
#[cfg(any(test, all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
pub(crate) fn test_profile_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let temp = create_test_profile().expect("create isolated client test profile");
        assert!(temp.path().is_absolute(), "test profile must be absolute");
        ensure_private_dir_at(temp.path(), None).expect("secure isolated client test profile");
        temp
    }).path()
}

#[cfg(any(test, all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
fn create_test_profile() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("aurora-client-test-");

    // The existing S4-3 isolated libtest runner explicitly mounts /s4qa
    // as private tmpfs and requires its config path to descend from
    // /s4qa/config. Keep that proof, not a flag-only escape to ProjectDirs.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(marker) = std::env::var_os("AURORA_S4_QA_ISOLATED") {
        let root = Path::new("/s4qa/config");
        let denied = || std::io::Error::new(std::io::ErrorKind::PermissionDenied, "invalid S4 test profile mount");
        let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
        if marker.as_os_str() != std::ffi::OsStr::new("1")
            || std::env::var_os("XDG_CONFIG_HOME").as_deref() != Some(root.as_os_str())
            || !mounts.lines().any(|line| {
                line.split_once(" - ").is_some_and(|(before, after)|
                    before.split_whitespace().nth(4) == Some("/s4qa")
                        && after.split_whitespace().next() == Some("tmpfs"))
            })
            || std::fs::canonicalize(root)?.as_path() != root
        {
            return Err(denied());
        }
        return builder.tempdir_in(root);
    }

    builder.tempdir()
}

// A read may initialize the private process root, but never creates or
// changes permissions on the config child. A creating call fails closed.
#[cfg(any(test, all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
fn test_profile_dir(root: &Path, child: &str, create: bool) -> std::io::Result<PathBuf> {
    assert!(matches!(child, "config" | "data"));
    let dir = root.join(child);
    if create {
        ensure_private_dir_at(&dir, Some(root))?;
    }
    Ok(dir)
}

// Only the explicit synthetic desktop preview uses a disposable profile.
// Keep standard demo/screenshot runs and every other client unchanged.
static PREVIEW_PROFILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn preview_requested(args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> bool {
    let (mut demo, mut no_local, mut no_auto_login) = (false, false, false);
    for arg in args {
        match arg.as_ref().to_str() {
            Some("--demo") => demo = true,
            Some("--no-local") => no_local = true,
            Some("--no-auto-login") => no_auto_login = true,
            _ => {}
        }
    }
    demo && no_local && no_auto_login
}

/// Call once before opening logs, GUI storage or account files. The caller
/// keeps the returned directory alive until the GUI and runtime have exited.
/// If creation fails, abort preview instead of falling back to the real profile.
pub fn begin_demo_preview(args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> std::io::Result<Option<tempfile::TempDir>> {
    if !preview_requested(args) {
        return Ok(None);
    }
    let temp = tempfile::Builder::new().prefix("aurora-preview-").tempdir()?;
    let root = temp.path();
    if !root.is_absolute() {
        return Err(std::io::Error::other("preview directory must be absolute"));
    }
    ensure_private_dir_at(root, None)?;
    PREVIEW_PROFILE.set(root.to_path_buf()).map_err(|_| std::io::Error::other("preview already active"))?;
    Ok(Some(temp))
}

pub fn preview_root() -> Option<&'static Path> {
    PREVIEW_PROFILE.get().map(PathBuf::as_path)
}

#[cfg(test)]
#[test]
fn preview_requires_all_three_exact_flags() {
    let flags = ["--demo", "--no-local", "--no-auto-login"];
    for mask in 0..8 {
        let args = flags.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, arg)| *arg);
        assert_eq!(preview_requested(args), mask == 7);
    }
    assert!(preview_requested(["--lang=zh-CN", "--no-auto-login", "--no-local", "--demo", "--demo"]));
    assert!(!preview_requested(["--no-auto-login=false", "--no-local", "--demo"]));
}

#[cfg(not(test))]
fn config_path_candidate() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
        .map(|d| d.config_dir().to_path_buf())
}

/// The same path as config_dir(), without creating it or changing permissions.
pub fn config_dir_for_read() -> PathBuf {
    if let Some(root) = preview_root() {
        return root.to_path_buf();
    }
    #[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
    if windows_test_profile_active() {
        return test_profile_dir(test_profile_root(), "config", false).expect("isolated test config read path");
    }
    #[cfg(test)]
    { test_profile_dir(test_profile_root(), "config", false).expect("isolated test config read path") }
    #[cfg(not(test))]
    { select_config_path(config_path_candidate()) }
}

pub fn config_dir() -> PathBuf {
    if let Some(root) = preview_root() {
        return root.to_path_buf();
    }
    #[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
    if windows_test_profile_active() {
        return test_profile_dir(test_profile_root(), "config", true).expect("create isolated test config directory");
    }
    #[cfg(test)]
    { test_profile_dir(test_profile_root(), "config", true).expect("create isolated test config directory") }
    #[cfg(not(test))]
    { resolve_config_dir(config_path_candidate()) }
}

/// Aurora's local data directory (used for non-config local data such as
/// timestamped pre-overwrite cloud save rollback backups).
pub fn local_data_dir() -> PathBuf {
    if let Some(root) = preview_root() {
        let dir = root.join("data");
        let _ = ensure_private_dir_at(&dir, Some(root));
        return dir;
    }
    #[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
    if windows_test_profile_active() {
        return test_profile_dir(test_profile_root(), "data", true).expect("create isolated test data directory");
    }
    #[cfg(test)]
    { test_profile_dir(test_profile_root(), "data", true).expect("create isolated test data directory") }
    #[cfg(not(test))]
    { resolve_local_data_dir(directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").map(|d| d.data_local_dir().to_path_buf())) }
}

pub(crate) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(root) = preview_root() {
        return ensure_private_dir_at(dir, Some(root));
    }
    #[cfg(all(not(test), target_os = "windows", debug_assertions, feature = "windows-test-profile"))]
    if windows_test_profile_active() {
        return ensure_test_private_dir(dir);
    }
    #[cfg(test)]
    { ensure_test_private_dir(dir) }
    #[cfg(not(test))]
    {
        let proj = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust");
        let config_base = proj
            .as_ref()
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(fallback_config_dir);
        if dir.starts_with(&config_base) {
            return ensure_private_dir_at(dir, Some(&config_base));
        }
        let data_base = proj
            .as_ref()
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(fallback_local_data_dir);
        if dir.starts_with(&data_base) {
            return ensure_private_dir_at(dir, Some(&data_base));
        }
        ensure_private_dir_at(dir, None)
    }
}

#[cfg(any(test, all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
fn ensure_test_private_dir(dir: &Path) -> std::io::Result<()> {
    let root = test_profile_root();
    if dir.starts_with(root) {
        return ensure_private_dir_at(dir, Some(root));
    }
    // Explicit fixture paths (including the pinned QA scopes) retain
    // their normal permissions checks. Never consult ProjectDirs here.
    ensure_private_dir_at(dir, None)
}

fn ensure_private_dir_at(dir: &Path, base: Option<&Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(dir)?;
        let uid = unsafe { libc::getuid() };
        let tighten = |p: &Path| -> std::io::Result<()> {
            let meta = std::fs::symlink_metadata(p)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "config directory is a symlink or not a directory"));
            }
            if meta.uid() != uid {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "config directory owned by another user"));
            }
            if meta.permissions().mode() & 0o777 != 0o700 {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        };
        if let Some(root) = base.filter(|r| dir.starts_with(r)) {
            let mut cur = root.to_path_buf();
            if cur.exists() {
                tighten(&cur)?;
            }
            if let Ok(rel) = dir.strip_prefix(root) {
                for comp in rel.components() {
                    cur.push(comp);
                    tighten(&cur)?;
                }
            }
        } else {
            tighten(dir)?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = base;
        std::fs::create_dir_all(dir)
    }
}

fn accounts_path(dir: &Path) -> PathBuf {
    dir.join("accounts.json")
}

fn credentials_path(dir: &Path) -> PathBuf {
    dir.join("credentials.json")
}

/// The saved accounts, without credentials (see [`credentials`]).
pub fn load() -> Vec<SavedAccount> {
    if preview_root().is_some() {
        return Vec::new();
    }
    load_with(&config_dir(), &secrets::OsKeyring)
}

fn load_with(dir: &Path, backend: &impl SecretBackend) -> Vec<SavedAccount> {
    let p = accounts_path(dir);
    match std::fs::symlink_metadata(&p) {
        Ok(meta) if meta.file_type().is_symlink() => {
            tracing::warn!("refusing to read symlinked accounts file {}", p.display());
            return Vec::new();
        }
        Ok(_) => {}
        Err(_) => return Vec::new(),
    }
    let mut list: Vec<SavedAccount> = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    // Files from before the credential store held the tokens in plain text:
    // move them out into the OS keyring (or 0600 fallback file if unavailable),
    // then rewrite accounts.json without them only once every secret persisted.
    if list.iter().any(|a| !a.refresh_token.is_empty() || a.guard_data.is_some()) {
        let mut all_saved = true;
        for a in &mut list {
            if !a.refresh_token.is_empty() || a.guard_data.is_some() {
                if !save_secret_with(dir, backend, &a.account_name, &a.refresh_token, a.guard_data.as_deref()) {
                    all_saved = false;
                }
                a.refresh_token.clear();
                a.guard_data = None;
            }
        }
        if all_saved {
            write_at(dir, &list);
        } else {
            tracing::warn!("deferring accounts.json rewrite because legacy credentials could not be migrated");
        }
    }
    list
}

/// A saved account with its refresh token and Steam Guard data from the
/// credential store (or `0600` fallback file when no credential store is
/// available). The token is empty when neither has it: the account needs its
/// password again.
pub fn credentials(account: &str) -> Option<SavedAccount> {
    if preview_root().is_some() {
        return None;
    }
    static MIGRATION: std::sync::Once = std::sync::Once::new();
    let dir = config_dir();
    MIGRATION.call_once(|| {
        if std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_none() && std::env::var_os("AURORA_ODIN_SESSION").is_none() {
            migrate_fallback_with(&dir, &secrets::OsKeyring);
        }
    });
    credentials_with(&dir, &secrets::OsKeyring, account)
}

fn credentials_with(dir: &Path, backend: &impl SecretBackend, account: &str) -> Option<SavedAccount> {
    let mut acc = find_with(dir, backend, account)?;
    // A fallback entry holds the last saved credentials, even if the keyring
    // still contains an older token from before it became unavailable.
    if let Some(fb) = fallback_store::get(dir, &acc.account_name) {
        acc.refresh_token = fb.refresh_token;
        acc.guard_data = fb.guard_data;
    } else if let Ok((token, guard)) = backend.load(&acc.account_name) {
        acc.refresh_token = token.unwrap_or_default();
        acc.guard_data = guard;
    }
    Some(acc)
}

/// Write the account list (credentials are skipped by serde), readable
/// only by the user.
fn write_at(dir: &Path, list: &[SavedAccount]) {
    let p = accounts_path(dir);
    match serde_json::to_string_pretty(list) {
        Ok(json) => {
            if let Err(e) = write_private(&p, json.as_bytes()) {
                tracing::error!("could not save accounts: {e}");
            }
        }
        Err(e) => tracing::error!("could not encode accounts: {e}"),
    }
}

fn save_secret_with(dir: &Path, backend: &impl SecretBackend, account: &str, refresh_token: &str, guard_data: Option<&str>) -> bool {
    match backend.save(account, refresh_token, guard_data) {
        Ok(()) => {
            let _ = fallback_store::remove(dir, account);
            true
        }
        Err(_) => match fallback_store::set(dir, account, refresh_token, guard_data) {
            Ok(()) => true,
            Err(fe) => {
                tracing::error!("could not save fallback credentials for {account}: {fe}");
                false
            }
        },
    }
}

fn migrate_fallback_with(dir: &Path, backend: &impl SecretBackend) {
    let creds_file = credentials_path(dir);
    match std::fs::symlink_metadata(&creds_file) {
        Ok(meta) if meta.file_type().is_symlink() => {
            tracing::warn!("refusing to migrate symlinked fallback credentials file {}", creds_file.display());
            return;
        }
        Ok(_) => {}
        Err(_) => return,
    }
    let mut map = fallback_store::load_all(dir);
    if map.is_empty() {
        let _ = std::fs::remove_file(&creds_file);
        return;
    }
    let keys: Vec<String> = map.keys().cloned().collect();
    let mut migrated = 0usize;
    for key in keys {
        let Some(secret) = map.get(&key) else { continue };
        match backend.save(&key, &secret.refresh_token, secret.guard_data.as_deref()) {
            Ok(()) => {
                tracing::info!("migrated saved sign-in for {key} from 0600 fallback file to OS credential store");
                map.remove(&key);
                migrated += 1;
            }
            Err(e) => {
                tracing::debug!("OS credential store unavailable while migrating fallback credentials: {e}");
                break;
            }
        }
    }
    if migrated > 0 {
        if let Err(e) = fallback_store::save_all(dir, &map) {
            tracing::warn!("could not update fallback credentials after migration: {e}");
        }
    }
}

fn open_unique_temp(dir: &Path, base_name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(pid);
        h.write_u64(seq);
        let tag = h.finish();
        let candidate = dir.join(format!(".{base_name}.{pid}-{seq}-{tag:016x}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(f) => return Ok((f, candidate)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create unique temporary file"))
}

/// Replace `path` with `bytes`, mode 0600 on Unix inside a 0700 parent dir,
/// using a unique `O_EXCL` temporary file.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    ensure_private_dir(dir)?;
    write_in_private_dir(dir, path, bytes)
}

fn write_in_private_dir(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "refusing to overwrite symlink"));
        }
    }
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let (mut f, tmp) = open_unique_temp(dir, base_name)?;
    let res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

// Separate from extensions' deferred eframe snapshot and from the login store.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GameLanguageBook {
    owner: SteamId,
    choices: BTreeMap<model::AppId, String>,
}

const GAME_LANGUAGE_MAX: usize = 256 * 1024;
static GAME_LANGUAGE_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn game_language_file(base: &Path, owner: SteamId) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind;
    if owner == 0 {
        return Err(ErrorKind::InvalidInput.into());
    }
    match std::fs::symlink_metadata(base) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(base.join(format!("game-languages-{owner}.json")))
}

fn read_game_language_file(path: &Path, owner: SteamId) -> std::io::Result<GameLanguageBook> {
    use std::io::{ErrorKind, Read};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(GameLanguageBook { owner, choices: BTreeMap::new() });
        }
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { // FILE_ATTRIBUTE_REPARSE_POINT
            return Err(ErrorKind::InvalidData.into());
        }
    }
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(GAME_LANGUAGE_MAX as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > GAME_LANGUAGE_MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    let book: GameLanguageBook = serde_json::from_slice(&bytes)
        .map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err))?;
    if book.owner != owner || book.choices.iter().any(|(&id, value)| {
        id == 0 || (!value.is_empty() && !crate::game_language::platform_key(value))
    }) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(book)
}

fn save_game_language_at(
    base: &Path,
    owner: SteamId,
    app: model::AppId,
    expected: &str,
    chosen: &str,
) -> std::io::Result<Option<String>> {
    use std::io::{Error, ErrorKind};
    if app == 0 || (!chosen.is_empty() && !crate::game_language::platform_key(chosen)) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let path = game_language_file(base, owner)?;
    let mut book = read_game_language_file(&path, owner)?;
    if book.choices.get(&app).map_or("", String::as_str) != expected {
        return Err(Error::new(ErrorKind::WouldBlock, "game language changed; reopen properties"));
    }
    // Missing and explicitly cleared preferences both mean "follow game".
    // A no-op returns this verified value without replacing the store.
    if expected == chosen {
        return Ok(Some(chosen.to_owned()));
    }
    book.choices.insert(app, chosen.to_owned());
    let bytes = serde_json::to_vec(&book)
        .map_err(|err| Error::new(ErrorKind::InvalidData, err))?;
    if bytes.len() > GAME_LANGUAGE_MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    write_private(&path, &bytes)?;
    // A replace without an exact readback is not a receipt and is never retried
    // or undone blindly. The next authenticated load may reconcile the value.
    Ok(read_game_language_file(&path, owner).ok()
        .and_then(|mut live| live.choices.remove(&app))
        .filter(|saved| saved == chosen))
}

/// Read only one account's local game-language overrides. Not a depot operation.
pub fn game_language_preferences(owner: SteamId) -> std::io::Result<BTreeMap<model::AppId, String>> {
    if qa_play_active() {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let path = game_language_file(&config_dir_for_read(), owner)?;
    read_game_language_file(&path, owner).map(|book| book.choices)
}

/// Persist a presentation-checked value before publishing any live change.
/// Private QA may not fall through to this production configuration route.
pub fn save_game_language_preference(
    owner: SteamId, app: model::AppId, expected: &str, chosen: &str,
) -> std::io::Result<Option<String>> {
    if qa_play_active() {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let _guard = GAME_LANGUAGE_WRITE.lock()
        .map_err(|_| std::io::Error::other("game-language store unavailable"))?;
    save_game_language_at(&config_dir_for_read(), owner, app, expected, chosen)
}

#[test]
fn w38_language_durable_readback_is_per_owner_and_app_and_rejects_stale_or_failed_save() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    assert_eq!(save_game_language_at(p, 7, 42, "", "").unwrap().as_deref(), Some(""));
    assert!(!game_language_file(p, 7).unwrap().exists(), "no-op must not create a store");
    assert_eq!(save_game_language_at(p, 7, 42, "", "japanese").unwrap().as_deref(), Some("japanese"));
    assert_eq!(save_game_language_at(p, 7, 43, "", "french").unwrap().as_deref(), Some("french"));
    assert_eq!(save_game_language_at(p, 8, 42, "", "schinese").unwrap().as_deref(), Some("schinese"));
    let a = game_language_file(p, 7).unwrap();
    let b = game_language_file(p, 8).unwrap();
    let old = std::fs::read(&a).unwrap();
    assert_eq!(save_game_language_at(p, 7, 42, "", "english").unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock);
    assert_eq!(save_game_language_at(p, 7, 44, "japanese", "french").unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock);
    assert_eq!(save_game_language_at(p, 7, 44, "japanese", "japanese").unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock);
    assert_eq!(save_game_language_at(p, 7, 44, "", "").unwrap().as_deref(), Some(""));
    assert_eq!(save_game_language_at(p, 7, 42, "japanese", "japanese").unwrap().as_deref(),
        Some("japanese"));
    assert!(save_game_language_at(p, 7, 42, "japanese", "../invalid").is_err());
    assert_eq!(std::fs::read(&a).unwrap(), old);
    assert_eq!(read_game_language_file(&b, 8).unwrap().choices[&42], "schinese");
    assert!(read_game_language_file(&a, 8).is_err());
    // A directory in place of the store fails without a fallback or publication.
    std::fs::create_dir(game_language_file(p, 9).unwrap()).unwrap();
    assert!(save_game_language_at(p, 9, 42, "", "english").is_err());
    assert_eq!(save_game_language_at(p, 7, 42, "japanese", "").unwrap().as_deref(), Some(""));
    let cleared = std::fs::read(&a).unwrap();
    assert_eq!(save_game_language_at(p, 7, 42, "", "").unwrap().as_deref(), Some(""));
    assert_eq!(std::fs::read(&a).unwrap(), cleared);
    assert_eq!(save_game_language_at(p, 7, 44, "", "french").unwrap().as_deref(), Some("french"));
    let book = read_game_language_file(&a, 7).unwrap();
    assert_eq!(book.choices[&42], "");
    assert_eq!(book.choices[&43], "french");
    assert_eq!(book.choices[&44], "french");
}

/// Copy `src` to `dst` with mode 0600 on Unix inside 0700 parent directories.
pub(crate) fn copy_private(src: &Path, dst: &Path) -> std::io::Result<()> {
    let dir = dst.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    ensure_private_dir(dir)?;
    let mut reader = std::fs::File::open(src)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(dst)?;
    let result = std::io::copy(&mut reader, &mut file).and_then(|_| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(dst);
    }
    result
}

pub fn find(account: &str) -> Option<SavedAccount> {
    if preview_root().is_some() {
        return None;
    }
    find_with(&config_dir(), &secrets::OsKeyring, account)
}

fn find_with(dir: &Path, backend: &impl SecretBackend, account: &str) -> Option<SavedAccount> {
    load_with(dir, backend).into_iter().find(|a| a.account_name.eq_ignore_ascii_case(account))
}

/// Insert or update by account name, keeping fields the new value leaves
/// empty. Its credentials go to the OS credential store, falling back to a
/// `0600` file if no credential store daemon is available.
pub fn upsert(acc: SavedAccount) {
    if preview_root().is_some() {
        return;
    }
    upsert_with(&config_dir(), &secrets::OsKeyring, acc);
}

fn upsert_with(dir: &Path, backend: &impl SecretBackend, mut acc: SavedAccount) {
    let has_token = !acc.refresh_token.is_empty();
    let has_guard = acc.guard_data.as_deref().is_some_and(|g| !g.is_empty());
    if has_token {
        if !has_guard {
            acc.guard_data = match fallback_store::get(dir, &acc.account_name) {
                Some(fb) => fb.guard_data.filter(|g| !g.is_empty()),
                None if backend.available() => backend.load(&acc.account_name).ok().and_then(|(_, guard)| guard).filter(|g| !g.is_empty()),
                None => None,
            };
        }
        save_secret_with(dir, backend, &acc.account_name, &acc.refresh_token, acc.guard_data.as_deref());
        acc.refresh_token.clear();
        acc.guard_data = None;
    } else if has_guard {
        let existing_token = match fallback_store::get(dir, &acc.account_name) {
            Some(fb) => fb.refresh_token,
            None if backend.available() => backend.load(&acc.account_name).ok().and_then(|(tok, _)| tok).unwrap_or_default(),
            None => String::new(),
        };
        save_secret_with(dir, backend, &acc.account_name, &existing_token, acc.guard_data.as_deref());
        acc.guard_data = None;
    }
    let mut list = load_with(dir, backend);
    if let Some(old) = list.iter().find(|a| a.account_name.eq_ignore_ascii_case(&acc.account_name)) {
        if acc.persona_name.is_empty() {
            acc.persona_name = old.persona_name.clone();
        }
        if acc.avatar_hash.as_deref().is_none_or(str::is_empty) {
            acc.avatar_hash = old.avatar_hash.clone();
        }
    } else if acc.avatar_hash.as_deref().is_some_and(str::is_empty) {
        acc.avatar_hash = None;
    }
    list.retain(|a| !a.account_name.eq_ignore_ascii_case(&acc.account_name));
    list.insert(0, acc);
    write_at(dir, &list);
}

pub fn update(account: &str, f: impl FnOnce(&mut SavedAccount)) {
    if preview_root().is_some() {
        return;
    }
    update_with(&config_dir(), &secrets::OsKeyring, account, f);
}

fn update_with(dir: &Path, backend: &impl SecretBackend, account: &str, f: impl FnOnce(&mut SavedAccount)) {
    let mut list = load_with(dir, backend);
    if let Some(a) = list.iter_mut().find(|a| a.account_name.eq_ignore_ascii_case(account)) {
        f(a);
        write_at(dir, &list);
    }
}

/// Forget an account and its credentials.
pub fn remove(account: &str) {
    if preview_root().is_some() {
        return;
    }
    remove_with(&config_dir(), &secrets::OsKeyring, account);
}

fn remove_with(dir: &Path, backend: &impl SecretBackend, account: &str) {
    if let Err(e) = backend.delete(account) {
        tracing::warn!("couldn't delete the saved sign-in of {account} from OS credential store: {e}");
    }
    if let Err(e) = fallback_store::remove(dir, account) {
        tracing::warn!("couldn't delete fallback credentials for {account}: {e}");
    }
    let mut list = load_with(dir, backend);
    list.retain(|a| !a.account_name.eq_ignore_ascii_case(account));
    write_at(dir, &list);
}

trait SecretBackend {
    fn available(&self) -> bool {
        true
    }
    fn load(&self, account: &str) -> Result<(Option<String>, Option<String>), String>;
    fn save(&self, account: &str, refresh_token: &str, guard_data: Option<&str>) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The OS credential store. Each account has two entries (refresh token,
/// Steam Guard data), keyed by the lowercase account name.
mod secrets {
    use super::SecretBackend;

    const SERVICE: &str = "dev.SteamInRust.SteamInRust";

    pub struct OsKeyring;

    fn entry(kind: &str, account: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(&format!("{SERVICE}.{kind}"), &account.to_lowercase())
    }

    fn get(kind: &str, account: &str) -> keyring::Result<Option<String>> {
        match entry(kind, account)?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn set(kind: &str, account: &str, value: Option<&str>) -> keyring::Result<()> {
        let e = entry(kind, account)?;
        match value {
            Some(v) if !v.is_empty() => e.set_password(v),
            _ => match e.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(err),
            },
        }
    }

    use std::sync::atomic::{AtomicBool, Ordering};

    static KEYRING_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

    static ACCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn access<T>(operation: impl FnOnce() -> keyring::Result<T>) -> Result<T, String> {
        // Concurrent first reads must share the outcome of a single unlock prompt.
        let _access = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        if KEYRING_UNAVAILABLE.load(Ordering::Acquire) {
            return Err("keyring unavailable this session".into());
        }
        operation().map_err(|error| {
            KEYRING_UNAVAILABLE.store(true, Ordering::Release);
            tracing::debug!("OS credential store unavailable this session: {error}");
            error.to_string()
        })
    }

    impl SecretBackend for OsKeyring {
        fn available(&self) -> bool {
            !KEYRING_UNAVAILABLE.load(Ordering::Acquire)
        }

        fn load(&self, account: &str) -> Result<(Option<String>, Option<String>), String> {
            access(|| Ok((get("refresh-token", account)?, get("guard-data", account)?)))
        }

        fn save(&self, account: &str, refresh_token: &str, guard_data: Option<&str>) -> Result<(), String> {
            access(|| {
                set("refresh-token", account, Some(refresh_token))?;
                set("guard-data", account, guard_data)
            })
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            access(|| {
                set("refresh-token", account, None)?;
                set("guard-data", account, None)
            })
        }
    }
}

/// `0600` file fallback used only when the OS credential store is unavailable
/// (e.g. headless or minimal Linux without a Secret Service daemon).
mod fallback_store {
    use super::{BTreeMap, Path, credentials_path, write_private};
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Default, Serialize, Deserialize)]
    pub struct StoredSecret {
        #[serde(default)]
        pub refresh_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guard_data: Option<String>,
    }

    impl std::fmt::Debug for StoredSecret {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StoredSecret")
                .field("refresh_token", &"[REDACTED]")
                .field("guard_data", &self.guard_data.as_ref().map(|_| "[REDACTED]"))
                .finish()
        }
    }

    pub fn load_all(dir: &Path) -> BTreeMap<String, StoredSecret> {
        let p = credentials_path(dir);
        match std::fs::symlink_metadata(&p) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!("refusing to read symlinked fallback credentials file {}", p.display());
                return BTreeMap::new();
            }
            Ok(_) => {}
            Err(_) => return BTreeMap::new(),
        }
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_all(dir: &Path, map: &BTreeMap<String, StoredSecret>) -> std::io::Result<()> {
        let p = credentials_path(dir);
        if map.is_empty() {
            match std::fs::remove_file(&p) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let json = serde_json::to_string_pretty(map)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_private(&p, json.as_bytes())
    }

    pub fn get(dir: &Path, account: &str) -> Option<StoredSecret> {
        let mut map = load_all(dir);
        let key = account.to_lowercase();
        map.remove(&key).or_else(|| {
            let legacy = map.keys().find(|k| k.eq_ignore_ascii_case(account)).cloned()?;
            map.remove(&legacy)
        })
    }

    pub fn set(dir: &Path, account: &str, refresh_token: &str, guard_data: Option<&str>) -> std::io::Result<()> {
        let mut map = load_all(dir);
        let key = account.to_lowercase();
        map.retain(|k, _| !k.eq_ignore_ascii_case(account));
        let guard = guard_data.filter(|g| !g.is_empty()).map(str::to_string);
        if refresh_token.is_empty() && guard.is_none() {
            map.remove(&key);
        } else {
            map.insert(key, StoredSecret { refresh_token: refresh_token.to_string(), guard_data: guard });
        }
        save_all(dir, &map)
    }

    pub fn remove(dir: &Path, account: &str) -> std::io::Result<()> {
        let p = credentials_path(dir);
        match std::fs::symlink_metadata(&p) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!("refusing to modify symlinked fallback credentials file {}", p.display());
                return Ok(());
            }
            Ok(_) => {}
            Err(_) => return Ok(()),
        }
        let mut map = load_all(dir);
        let before = map.len();
        map.retain(|k, _| !k.eq_ignore_ascii_case(account));
        if map.len() != before {
            save_all(dir, &map)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_impls_redact_passwords_codes_keys_and_tokens() {
        let login = crate::Command::LoginPassword { account: "alice".into(), password: "super_secret_pw".into() };
        let login_dbg = format!("{login:?}");
        assert!(login_dbg.contains("alice"));
        assert!(!login_dbg.contains("super_secret_pw"), "password leaked in Command Debug: {login_dbg}");

        let code = crate::Command::SubmitCode("987654".into());
        assert!(!format!("{code:?}").contains("987654"), "Steam Guard code leaked in Command Debug");

        let key = crate::Command::ActivateKey { key: "AAAAA-BBBBB-CCCCC".into() };
        assert!(!format!("{key:?}").contains("AAAAA-BBBBB-CCCCC"), "CD key leaked in Command Debug");

        let saved = SavedAccount {
            account_name: "alice".into(),
            steam_id: 76561198000000001,
            persona_name: "Alice".into(),
            avatar_hash: None,
            refresh_token: "eyJhbGciOi.secret_refresh".into(),
            guard_data: Some("guard_machine_secret".into()),
        };
        let saved_dbg = format!("{saved:?}");
        assert!(saved_dbg.contains("alice"));
        assert!(!saved_dbg.contains("secret_refresh"), "refresh_token leaked in SavedAccount Debug: {saved_dbg}");
        assert!(!saved_dbg.contains("guard_machine_secret"), "guard_data leaked in SavedAccount Debug: {saved_dbg}");
    }

    #[cfg(unix)]
    #[test]
    fn write_private_uses_excl_temp_and_0700_0600_perms() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sir-store-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("cfg").join("offline").join("123");
        std::fs::create_dir_all(&sub).unwrap();
        // Start with loose 0755 permissions to verify write_private tightens it to 0700!
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let target = sub.join("account.json");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "untouched").unwrap();
        // Plant the old predictable `.tmp` symlink (`account.tmp`).
        std::os::unix::fs::symlink(&victim, target.with_extension("tmp")).unwrap();

        write_private(&target, b"{\"ok\":true}").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched", "predictable .tmp symlink was followed!");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&sub).unwrap().permissions().mode() & 0o777, 0o700);

        // Verify copy_private (used by cloud-backups) sets 0600 even from a 0644 source!
        let src_save = dir.join("save.dat");
        std::fs::write(&src_save, b"save-bytes").unwrap();
        std::fs::set_permissions(&src_save, std::fs::Permissions::from_mode(0o644)).unwrap();
        let bkp = dir.join("cfg").join("cloud-backups").join("570").join("99").join("save.dat");
        copy_private(&src_save, &bkp).unwrap();
        assert_eq!(std::fs::metadata(&bkp).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(bkp.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

        // Verify offline::write sets 0600!
        let off = dir.join("cfg").join("offline").join("123").join("playtime.json");
        crate::offline::write(&off, &vec![1u32, 2, 3]);
        assert_eq!(std::fs::metadata(&off).unwrap().permissions().mode() & 0o777, 0o600);

        // Check the production fallback's naming purely, without creating
        // or inspecting that stable path. The unit-test locator gets an
        // actual private 0700 directory under its own unique profile.
        let uid = unsafe { libc::getuid() };
        assert_eq!(fallback_config_dir(), PathBuf::from(format!("/tmp/steaminrust-{uid}")));
        let fb = config_dir();
        assert!(fb.is_absolute());
        assert_ne!(fb, Path::new("."));
        assert_eq!(fb, test_profile_root().join("config"));
        assert_eq!(std::fs::metadata(&fb).unwrap().permissions().mode() & 0o777, 0o700);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w17_managed_windows_profile_marker_is_exact_and_never_a_path() {
        use std::ffi::OsStr;
        assert_eq!(windows_test_profile_marker(None), Ok(false));
        assert_eq!(windows_test_profile_marker(Some(OsStr::new("1"))), Ok(true));
        for invalid in ["", "0", "true", "01", " 1", "fixture/path"] {
            assert!(windows_test_profile_marker(Some(OsStr::new(invalid))).is_err());
        }
    }

    #[test]
    fn w52_cloud_space_read_path_stays_in_the_synthetic_profile() {
        let root = test_profile_root();
        let candidate = root.join("data");
        // A read must not create the data child or switch to a real profile.
        // Other tests may already have created this process-wide test child.
        assert_eq!(local_data_dir_for_read(), candidate);
        assert_eq!(local_data_dir(), candidate);
        assert_ne!(config_dir_for_read(), candidate);
    }

    #[test]
    fn w17_test_profile_config_and_data_are_private_and_shared_across_threads() {
        let root = test_profile_root();
        assert!(root.is_absolute());
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("aurora-client-test-"));
        let read = config_dir_for_read();
        assert_eq!(read, root.join("config"));
        assert_eq!(config_dir(), read);
        let data = local_data_dir();
        assert_eq!(data, root.join("data"));
        assert_ne!(read, data);
        let workers: Vec<_> = (0..3).map(|_| std::thread::spawn(|| {
            (test_profile_root().to_path_buf(), config_dir_for_read(), config_dir(), local_data_dir())
        })).collect();
        for worker in workers {
            let (actual_root, actual_read, actual_config, actual_data) = worker.join().unwrap();
            assert_eq!(actual_root.as_path(), root);
            assert_eq!(actual_read, read);
            assert_eq!(actual_config, read);
            assert_eq!(actual_data, data);
        }
        assert!(read.is_dir() && data.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [root, read.as_path(), data.as_path()] {
                assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
        let other = tempfile::Builder::new().prefix("aurora-client-test-").tempdir().unwrap();
        assert_ne!(other.path(), root);
    }

    #[test]
    fn w17_profile_read_does_not_create_and_write_failure_has_no_fallback() {
        // A fresh fixture root avoids depending on the other test threads'
        // use of the process-wide config/data paths.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = test_profile_dir(root, "config", false).unwrap();
        assert_eq!(config, root.join("config"));
        assert!(!config.exists());
        assert_eq!(test_profile_dir(root, "config", true).unwrap(), config);
        assert!(config.is_dir());
        let data = root.join("data");
        std::fs::write(&data, b"fixture blocker").unwrap();
        assert!(test_profile_dir(root, "data", true).is_err());
        assert_eq!(std::fs::read(&data).unwrap(), b"fixture blocker");
        assert_eq!(test_profile_dir(root, "data", false).unwrap(), data);
    }

    struct MockKeyring {
        available: std::sync::atomic::AtomicBool,
        entries: std::sync::Mutex<BTreeMap<String, (String, Option<String>)>>,
    }

    impl MockKeyring {
        fn available() -> Self {
            Self {
                available: std::sync::atomic::AtomicBool::new(true),
                entries: std::sync::Mutex::new(BTreeMap::new()),
            }
        }

        fn unavailable() -> Self {
            Self {
                available: std::sync::atomic::AtomicBool::new(false),
                entries: std::sync::Mutex::new(BTreeMap::new()),
            }
        }

        fn set_available(&self, on: bool) {
            self.available.store(on, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl SecretBackend for MockKeyring {
        fn load(&self, account: &str) -> Result<(Option<String>, Option<String>), String> {
            if !self.available.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("no secret service daemon".into());
            }
            let guard = self.entries.lock().unwrap();
            match guard.get(&account.to_lowercase()) {
                Some((t, g)) => Ok((Some(t.clone()), g.clone())),
                None => Ok((None, None)),
            }
        }

        fn save(&self, account: &str, refresh_token: &str, guard_data: Option<&str>) -> Result<(), String> {
            if !self.available.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("no secret service daemon".into());
            }
            let mut guard = self.entries.lock().unwrap();
            guard.insert(
                account.to_lowercase(),
                (refresh_token.to_string(), guard_data.filter(|g| !g.is_empty()).map(str::to_string)),
            );
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            if !self.available.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("no secret service daemon".into());
            }
            self.entries.lock().unwrap().remove(&account.to_lowercase());
            Ok(())
        }
    }

    fn temp_store_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sir-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_account(name: &str, token: &str, guard: Option<&str>) -> SavedAccount {
        SavedAccount {
            account_name: name.into(),
            steam_id: 76561198000000001,
            persona_name: "Alice".into(),
            avatar_hash: Some("deadbeef".into()),
            refresh_token: token.into(),
            guard_data: guard.map(str::to_string),
        }
    }

    #[test]
    fn metadata_operations_do_not_access_keyring_with_fallback_credentials() {
        struct UnexpectedKeyring;
        impl SecretBackend for UnexpectedKeyring {
            fn load(&self, _: &str) -> Result<(Option<String>, Option<String>), String> { panic!("unexpected load") }
            fn save(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> { panic!("unexpected save") }
            fn delete(&self, _: &str) -> Result<(), String> { panic!("unexpected delete") }
        }
        let dir = temp_store_dir("metadata-only");
        upsert_with(&dir, &MockKeyring::unavailable(), sample_account("Alice", "fallback", None));
        assert!(credentials_path(&dir).exists());
        assert_eq!(load_with(&dir, &UnexpectedKeyring).len(), 1);
        update_with(&dir, &UnexpectedKeyring, "alice", |acc| acc.persona_name = "changed".into());
        assert_eq!(find_with(&dir, &UnexpectedKeyring, "alice").unwrap().persona_name, "changed");
        assert_eq!(credentials_with(&dir, &UnexpectedKeyring, "Alice").unwrap().refresh_token, "fallback");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stored_secret_debug_redacts_tokens() {
        let secret = fallback_store::StoredSecret {
            refresh_token: "super_secret_refresh".into(),
            guard_data: Some("super_secret_guard".into()),
        };
        let dbg = format!("{secret:?}");
        assert!(!dbg.contains("super_secret_refresh"), "refresh_token leaked in StoredSecret Debug: {dbg}");
        assert!(!dbg.contains("super_secret_guard"), "guard_data leaked in StoredSecret Debug: {dbg}");
    }

    #[test]
    fn keyring_store_roundtrip_never_writes_tokens_to_disk() {
        let dir = temp_store_dir("keyring-roundtrip");
        let keyring = MockKeyring::available();

        upsert_with(&dir, &keyring, sample_account("Alice", "tok-1", Some("guard-1")));

        // accounts.json must not contain secrets, and no fallback file should exist.
        let accounts_raw = std::fs::read_to_string(accounts_path(&dir)).unwrap();
        assert!(!accounts_raw.contains("tok-1"));
        assert!(!accounts_raw.contains("guard-1"));
        assert!(!credentials_path(&dir).exists());

        // load() returns metadata without secrets; credentials() fetches from keyring (case-insensitive).
        let loaded = load_with(&dir, &keyring);
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].refresh_token.is_empty());
        assert!(loaded[0].guard_data.is_none());

        let creds = credentials_with(&dir, &keyring, "alice").unwrap();
        assert_eq!(creds.refresh_token, "tok-1");
        assert_eq!(creds.guard_data.as_deref(), Some("guard-1"));

        // Updating refresh token without guard_data preserves existing guard_data.
        upsert_with(&dir, &keyring, sample_account("Alice", "tok-2", None));
        let creds2 = credentials_with(&dir, &keyring, "ALICE").unwrap();
        assert_eq!(creds2.refresh_token, "tok-2");
        assert_eq!(creds2.guard_data.as_deref(), Some("guard-1"));

        // remove() clears both accounts.json and keyring.
        remove_with(&dir, &keyring, "alice");
        assert!(load_with(&dir, &keyring).is_empty());
        assert!(keyring.entries.lock().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_file_used_when_keyring_unavailable_and_migrated_when_available() {
        let dir = temp_store_dir("keyring-fallback");
        let keyring = MockKeyring::unavailable();

        upsert_with(&dir, &keyring, sample_account("Alice", "fallback-tok", Some("fallback-guard")));

        // accounts.json stays token-free; credentials.json holds the fallback secret with 0600 perms.
        let accounts_raw = std::fs::read_to_string(accounts_path(&dir)).unwrap();
        assert!(!accounts_raw.contains("fallback-tok"));
        let creds_file = credentials_path(&dir);
        assert!(creds_file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&creds_file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // Reading credentials while keyring is still unavailable succeeds via fallback file.
        let creds = credentials_with(&dir, &keyring, "alice").unwrap();
        assert_eq!(creds.refresh_token, "fallback-tok");
        assert_eq!(creds.guard_data.as_deref(), Some("fallback-guard"));

        // A later session can migrate the file when its OS keyring is available.
        keyring.set_available(true);
        migrate_fallback_with(&dir, &keyring);
        assert!(!creds_file.exists(), "fallback credentials.json should be removed once migrated");
        let migrated = credentials_with(&dir, &keyring, "alice").unwrap();
        assert_eq!(migrated.refresh_token, "fallback-tok");
        assert_eq!(migrated.guard_data.as_deref(), Some("fallback-guard"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_accounts_json_migrates_to_keyring_or_fallback() {
        // Case 1: OS keyring available -> legacy inline token moves into keyring.
        let dir_kr = temp_store_dir("legacy-to-keyring");
        let legacy_json = r#"[{
            "account_name": "LegacyUser",
            "steam_id": 76561198000000002,
            "persona_name": "Legacy",
            "avatar_hash": null,
            "refresh_token": "legacy-refresh-1",
            "guard_data": "legacy-guard-1"
        }]"#;
        write_private(&accounts_path(&dir_kr), legacy_json.as_bytes()).unwrap();
        let keyring = MockKeyring::available();

        let list = load_with(&dir_kr, &keyring);
        assert_eq!(list.len(), 1);
        assert!(list[0].refresh_token.is_empty());
        assert!(!std::fs::read_to_string(accounts_path(&dir_kr)).unwrap().contains("legacy-refresh-1"));
        assert!(!credentials_path(&dir_kr).exists());
        let creds = credentials_with(&dir_kr, &keyring, "legacyuser").unwrap();
        assert_eq!(creds.refresh_token, "legacy-refresh-1");
        assert_eq!(creds.guard_data.as_deref(), Some("legacy-guard-1"));
        let _ = std::fs::remove_dir_all(&dir_kr);

        // Case 2: OS keyring unavailable -> legacy inline token moves into 0600 fallback file (not lost!).
        let dir_fb = temp_store_dir("legacy-to-fallback");
        write_private(&accounts_path(&dir_fb), legacy_json.as_bytes()).unwrap();
        let no_keyring = MockKeyring::unavailable();

        let list_fb = load_with(&dir_fb, &no_keyring);
        assert_eq!(list_fb.len(), 1);
        assert!(!std::fs::read_to_string(accounts_path(&dir_fb)).unwrap().contains("legacy-refresh-1"));
        assert!(credentials_path(&dir_fb).exists());
        let creds_fb = credentials_with(&dir_fb, &no_keyring, "legacyuser").unwrap();
        assert_eq!(creds_fb.refresh_token, "legacy-refresh-1");
        assert_eq!(creds_fb.guard_data.as_deref(), Some("legacy-guard-1"));

        // Removing the account deletes the fallback file too.
        remove_with(&dir_fb, &no_keyring, "legacyuser");
        assert!(!credentials_path(&dir_fb).exists());
        let _ = std::fs::remove_dir_all(&dir_fb);
    }

    #[test]
    fn removing_one_saved_account_clears_its_credentials_without_affecting_other_accounts() {
        let dir = temp_store_dir("remove-isolation");
        let keyring = MockKeyring::available();

        let alice = SavedAccount {
            account_name: "Alice".into(),
            steam_id: 76561198000000101,
            persona_name: "Alice P".into(),
            avatar_hash: None,
            refresh_token: "alice-secret-token".into(),
            guard_data: Some("alice-guard".into()),
        };
        let bob = SavedAccount {
            account_name: "Bob".into(),
            steam_id: 76561198000000102,
            persona_name: "Bob P".into(),
            avatar_hash: None,
            refresh_token: "bob-secret-token".into(),
            guard_data: Some("bob-guard".into()),
        };

        upsert_with(&dir, &keyring, alice);
        upsert_with(&dir, &keyring, bob);
        // Also seed fallback credentials for both to verify remove_with cleans both stores.
        fallback_store::set(&dir, "alice", "alice-fallback", Some("alice-fb-guard")).unwrap();
        fallback_store::set(&dir, "bob", "bob-fallback", Some("bob-fb-guard")).unwrap();

        remove_with(&dir, &keyring, "ALICE");

        let remaining = load_with(&dir, &keyring);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].account_name, "Bob");
        assert!(credentials_with(&dir, &keyring, "alice").is_none());
        assert_eq!(keyring.load("alice").unwrap(), (None, None));
        assert!(fallback_store::get(&dir, "alice").is_none());

        // Fallback entry takes precedence while present, and Bob's keyring entry stays untouched too.
        let bob_fb_creds = credentials_with(&dir, &keyring, "bob").unwrap();
        assert_eq!(bob_fb_creds.refresh_token, "bob-fallback");
        assert_eq!(bob_fb_creds.guard_data.as_deref(), Some("bob-fb-guard"));
        assert_eq!(
            fallback_store::get(&dir, "bob").map(|s| (s.refresh_token, s.guard_data)),
            Some(("bob-fallback".into(), Some("bob-fb-guard".into())))
        );
        assert_eq!(
            keyring.load("bob").unwrap(),
            (Some("bob-secret-token".into()), Some("bob-guard".into()))
        );

        // Removing Bob's fallback file reveals Bob's intact keyring credentials via credentials_with.
        fallback_store::remove(&dir, "bob").unwrap();
        let bob_kr_creds = credentials_with(&dir, &keyring, "bob").unwrap();
        assert_eq!(bob_kr_creds.refresh_token, "bob-secret-token");
        assert_eq!(bob_kr_creds.guard_data.as_deref(), Some("bob-guard"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_preserves_existing_guard_avatar_and_token_on_empty_or_guard_only_updates() {
        let dir = temp_store_dir("upsert-preserve");
        let keyring = MockKeyring::available();

        upsert_with(&dir, &keyring, sample_account("Alice", "tok-1", Some("guard-1")));

        // Empty-string guard_data and avatar_hash must not wipe previously saved values.
        let mut empty_updates = sample_account("Alice", "tok-2", Some(""));
        empty_updates.avatar_hash = Some(String::new());
        empty_updates.persona_name.clear();
        upsert_with(&dir, &keyring, empty_updates);

        let after_empty = credentials_with(&dir, &keyring, "alice").unwrap();
        assert_eq!(after_empty.refresh_token, "tok-2");
        assert_eq!(after_empty.guard_data.as_deref(), Some("guard-1"));
        assert_eq!(after_empty.avatar_hash.as_deref(), Some("deadbeef"));
        assert_eq!(after_empty.persona_name, "Alice");

        // Guard-only upsert (empty refresh_token, non-empty guard_data) updates guard without losing token.
        let guard_only = sample_account("Alice", "", Some("guard-2"));
        upsert_with(&dir, &keyring, guard_only);
        let after_guard = credentials_with(&dir, &keyring, "alice").unwrap();
        assert_eq!(after_guard.refresh_token, "tok-2");
        assert_eq!(after_guard.guard_data.as_deref(), Some("guard-2"));

        // New account with empty avatar_hash normalizes to None instead of Some("").
        let mut bob = sample_account("Bob", "bob-tok", None);
        bob.avatar_hash = Some(String::new());
        upsert_with(&dir, &keyring, bob);
        assert_eq!(find_with(&dir, &keyring, "bob").unwrap().avatar_hash, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_migration_does_not_discard_accounts_tokens_when_both_stores_fail() {
        let dir = temp_store_dir("legacy-migration-safe");
        let legacy_json = r#"[{
            "account_name": "SafeUser",
            "steam_id": 76561198000000099,
            "persona_name": "Safe",
            "avatar_hash": null,
            "refresh_token": "legacy-must-survive",
            "guard_data": "legacy-guard-survive"
        }]"#;
        write_private(&accounts_path(&dir), legacy_json.as_bytes()).unwrap();
        // Occupy credentials.json with a directory so fallback_store::set cannot rename over it.
        std::fs::create_dir(credentials_path(&dir)).unwrap();
        let no_keyring = MockKeyring::unavailable();

        let in_mem = load_with(&dir, &no_keyring);
        assert_eq!(in_mem.len(), 1);
        // Returned in-memory list still omits secrets.
        assert!(in_mem[0].refresh_token.is_empty());
        assert!(in_mem[0].guard_data.is_none());
        // Disk accounts.json was NOT stripped while both stores failed!
        let still_on_disk = std::fs::read_to_string(accounts_path(&dir)).unwrap();
        assert!(still_on_disk.contains("legacy-must-survive"));

        // Once the obstacle clears, migration succeeds and strips accounts.json cleanly.
        std::fs::remove_dir(credentials_path(&dir)).unwrap();
        let migrated = load_with(&dir, &no_keyring);
        assert_eq!(migrated.len(), 1);
        assert!(!std::fs::read_to_string(accounts_path(&dir)).unwrap().contains("legacy-must-survive"));
        let creds = credentials_with(&dir, &no_keyring, "safeuser").unwrap();
        assert_eq!(creds.refresh_token, "legacy-must-survive");
        assert_eq!(creds.guard_data.as_deref(), Some("legacy-guard-survive"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_store_handles_mixed_case_legacy_keys_and_canonicalizes_updates() {
        let dir = temp_store_dir("fallback-mixed-case");
        let mixed = r#"{"Alice":{"refresh_token":"old-tok","guard_data":"old-guard"},"Bob":{"refresh_token":"bob-tok"}}"#;
        write_private(&credentials_path(&dir), mixed.as_bytes()).unwrap();

        let loaded = fallback_store::get(&dir, "alice").unwrap();
        assert_eq!(loaded.refresh_token, "old-tok");
        assert_eq!(loaded.guard_data.as_deref(), Some("old-guard"));

        // Updating under any casing replaces the legacy mixed-case key with canonical lowercase.
        fallback_store::set(&dir, "ALICE", "new-tok", Some("new-guard")).unwrap();
        let map = fallback_store::load_all(&dir);
        assert!(!map.contains_key("Alice"));
        assert_eq!(map.get("alice").unwrap().refresh_token, "new-tok");
        assert_eq!(map.get("Bob").unwrap().refresh_token, "bob-tok");

        // Removing Bob under lowercase removes the legacy mixed-case "Bob" key too.
        fallback_store::remove(&dir, "bob").unwrap();
        let map2 = fallback_store::load_all(&dir);
        assert_eq!(map2.len(), 1);
        assert!(map2.contains_key("alice"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn load_and_fallback_migration_refuse_symlinked_files() {
        let dir = temp_store_dir("symlink-guard");
        let outside = dir.join("outside.json");
        std::fs::write(&outside, r#"[{"account_name":"Evil","steam_id":1}]"#).unwrap();
        std::os::unix::fs::symlink(&outside, accounts_path(&dir)).unwrap();
        let keyring = MockKeyring::available();

        assert!(load_with(&dir, &keyring).is_empty());

        let outside_creds = dir.join("outside-creds.json");
        std::fs::write(&outside_creds, r#"{"alice":{"refresh_token":"leak"}}"#).unwrap();
        std::os::unix::fs::symlink(&outside_creds, credentials_path(&dir)).unwrap();
        migrate_fallback_with(&dir, &keyring);
        fallback_store::remove(&dir, "alice").unwrap();
        assert!(credentials_path(&dir).symlink_metadata().unwrap().file_type().is_symlink());
        assert!(keyring.entries.lock().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
