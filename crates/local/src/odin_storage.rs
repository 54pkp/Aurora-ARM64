//! Read-only preflight for existing libraries. Keep a missing selection visible.
//! A configured path is never proof of which filesystem the user selected.
//! Linux probes are blocking: run on discovery, user action or mount change,
//! never in a render loop. Do not substitute a parent path or another library.

pub use crate::storage_breakdown::VolumeCapacity;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{CheckedLibrary, preview, recheck};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static SCAN_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type ScannedLibraries = std::sync::RwLock<(u64, Vec<(PathBuf, Result<LibraryId, StorageError>)>)>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static LIBRARIES: ScannedLibraries = std::sync::RwLock::new((0, Vec::new()));

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn begin_scan_generation() -> u64 {
    let next = SCAN_GENERATION
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        .wrapping_add(1);
    if next == 0 {
        SCAN_GENERATION
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1)
    } else {
        next
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn probe_libraries(roots: &[PathBuf]) -> Vec<(PathBuf, Result<LibraryId, StorageError>)> {
    roots.iter().map(|root| (root.clone(), preview(root, None).map(|(id, _)| id))).collect()
}

/// Publish a batch scan's volume identities monotonically so a slower older
/// scan can never overwrite a newer scan's cached volume identities.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn publish_libraries_for_generation(
    generation: u64,
    entries: &[(PathBuf, Result<LibraryId, StorageError>)],
) -> u64 {
    publish_scanned_libraries(&LIBRARIES, generation, entries)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn publish_scanned_libraries(
    libraries: &ScannedLibraries,
    generation: u64,
    entries: &[(PathBuf, Result<LibraryId, StorageError>)],
) -> u64 {
    if let Ok(mut current) = libraries.write() {
        if generation >= current.0 {
            current.0 = generation;
            current.1 = entries.to_vec();
        }
        current.0
    } else {
        0
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn remember_libraries(roots: &[PathBuf]) {
    let generation = begin_scan_generation();
    let entries = probe_libraries(roots);
    let _ = publish_libraries_for_generation(generation, &entries);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn validate_scanned_entry(
    root: &Path,
    entry: Result<LibraryId, StorageError>,
) -> Result<LibraryId, StorageError> {
    let id = entry?;
    id.check_requested_location(root)?;
    Ok(id)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn scanned_library_with_generation(root: &Path) -> (Result<LibraryId, StorageError>, u64) {
    lookup_scanned_library(&LIBRARIES, root)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn lookup_scanned_library(
    libraries: &ScannedLibraries,
    root: &Path,
) -> (Result<LibraryId, StorageError>, u64) {
    let Ok(guard) = libraries.read() else {
        return (Err(StorageError::IdentityUnknown), 0);
    };
    let generation = guard.0;
    let entry = guard
        .1
        .iter()
        .find(|(path, _)| path == root)
        .map(|(_, id)| id.clone())
        .unwrap_or(Err(StorageError::Unavailable));
    (validate_scanned_entry(root, entry), generation)
}

/// Updates require the identity from local discovery. Never adopt whatever
/// now happens to be mounted just because an old game row still exists.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn scanned_library(root: &Path) -> Result<LibraryId, StorageError> {
    scanned_library_with_generation(root).0
}

/// Confirm read-only that `path` (without following any symlinks along its
/// path) belongs to the exact same live kernel mount as `expected`. Used by
/// volume media accounting so files on another mount/remount never fold into
/// this volume's ledger.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn path_matches_accounting_mount(
    path: &Path,
    expected_boot: &str,
    expected_mount: u64,
    expected_unique: Option<u64>,
    expected_point: &Path,
) -> bool {
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::MetadataExt;

    if expected_boot.is_empty() || expected_mount == 0 || !valid_root(path) {
        return false;
    }
    let Ok(entry) = fs::symlink_metadata(path) else {
        return false;
    };
    if !entry.is_file() || crate::is_symlink_or_reparse(&entry) {
        return false;
    }
    let Ok(owned) = openat2(
        CWD,
        path,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    ) else {
        return false;
    };
    let file = File::from(owned);
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || (meta.dev(), meta.ino()) != (entry.dev(), entry.ino()) {
        return false;
    }
    let Ok(fdinfo) = fs::read(format!("/proc/self/fdinfo/{}", file.as_raw_fd())) else {
        return false;
    };
    let Ok(mnt_id) = mount::fd_mount_id(&fdinfo) else {
        return false;
    };
    if mnt_id != expected_mount {
        return false;
    }
    let Ok(table) = fs::read("/proc/self/mountinfo") else {
        return false;
    };
    let Ok(mount_rec) = mount::mount_entry(&table, mnt_id, mount::Access::Launch) else {
        return false;
    };
    let point = PathBuf::from(OsString::from_vec(mount_rec.point));
    if point != expected_point {
        return false;
    }
    let Ok(boot) = fs::read_to_string("/proc/sys/kernel/random/boot_id") else {
        return false;
    };
    if boot.trim() != expected_boot {
        return false;
    }
    #[cfg(target_env = "gnu")]
    let live_unique = {
        use std::ffi::{c_char, c_int};
        #[repr(C, align(8))]
        struct Statx {
            mask: u32,
            unused: [u8; 140],
            mount_id: u64,
            rest: [u8; 104],
        }
        unsafe extern "C" {
            fn statx(fd: c_int, path: *const c_char, flags: c_int, mask: u32, buf: *mut Statx) -> c_int;
        }
        const AT_EMPTY_PATH: c_int = 0x1000;
        const UNIQUE: u32 = 0x4000;
        let mut buf = Statx { mask: 0, unused: [0; 140], mount_id: 0, rest: [0; 104] };
        // SAFETY: live O_PATH descriptor, static empty C string, aligned statx buffer.
        let rc = unsafe { statx(file.as_raw_fd(), c"".as_ptr(), AT_EMPTY_PATH, UNIQUE, &mut buf) };
        (rc == 0 && buf.mask & UNIQUE != 0 && buf.mount_id != 0).then_some(buf.mount_id)
    };
    #[cfg(not(target_env = "gnu"))]
    let live_unique: Option<u64> = None;
    if live_unique != expected_unique {
        return false;
    }
    let Ok(resolved) = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) else {
        return false;
    };
    resolved.starts_with(expected_point) && fs::canonicalize(path).ok().as_ref() == Some(&resolved)
}

#[cfg(any(target_os = "linux", test))]
mod mount;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use mount::check_move_paths;

#[cfg(test)]
mod tests;

/// Merge *unfiltered* configuration for the picker only. The caller retains
/// the selected path separately, even if it no longer appears in either file.
/// No filesystem access, directory creation, lowercasing or default selection.
pub fn configured_roots(root: &Path, folders: Option<&vdf::Obj>, extras: &str, selected: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut add = |path: &Path| {
        if valid_root(path) && !paths.iter().any(|p: &PathBuf| p == path) {
            paths.push(path.to_owned());
        }
    };
    add(root);
    if let Some(libraries) = folders.and_then(|doc| doc.obj("libraryfolders")) {
        for (index, entry) in libraries.iter() {
            if !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()) {
                if let Some(path) = entry.as_str().or_else(|| entry.get("path").and_then(vdf::Value::as_str)) {
                    add(Path::new(path));
                }
            }
        }
    }
    for line in extras.lines() {
        add(Path::new(line.trim()));
    }
    if let Some(path) = selected {
        add(path);
    }
    paths
}

fn valid_root(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && !path.components().any(|part| matches!(part, Component::ParentDir))
}

/// Whether `path` sits under a standard Linux removable media mount root
/// (such as an SD card under `/run/media`, `/media`, or `/mnt`).
pub fn is_removable_path(path: &Path) -> bool {
    ["/run/media", "/media", "/mnt"].iter().any(|base| path.starts_with(base))
}

/// Guard install target resolution so choosing an unmounted, read-only, or
/// redirected SD card / external library fails cleanly with its exact
/// [`StorageError`] instead of silently falling back to internal Btrfs storage.
pub fn ensure_no_fallback_target(
    requested: &Path,
    probe: Result<(LibraryId, Space), StorageError>,
    internal_root: &Path,
) -> Result<(LibraryId, Space), StorageError> {
    if !valid_root(requested) {
        return Err(StorageError::UnsafeDirectory);
    }
    let (id, space) = probe?;
    if id.root() != requested {
        return Err(StorageError::LibraryChanged);
    }
    if requested != internal_root
        && (id.canonical_root() == internal_root || id.canonical_root().starts_with(internal_root))
    {
        return Err(StorageError::LibraryChanged);
    }
    id.check_requested_location(requested)?;
    Ok((id, space))
}

/// Captured while the user can see and confirm the actual target. Persist
/// beside the request. A stale or missing identity requires a new confirmation.
/// Mount IDs are local to a boot, not permanent identifiers of removable media.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LibraryId {
    root: PathBuf,
    canonical: PathBuf,
    boot: String,
    mount: u64,
    unique_mount: Option<u64>,
    // Set only for live probes on older kernels. Never serialize a fallback
    // approval that would let a reused legacy ID authorize a restored job.
    #[serde(skip)]
    session_only: bool,
    mount_point: PathBuf,
    device: u64,
    root_inode: u64,
    apps_inode: u64,
    /// Device number of `steamapps`. Btrfs subvolumes report a different
    /// `st_dev` than the library root while sharing its mount ID. Missing in
    /// identities saved before subvolume support, which must be reconfirmed.
    #[serde(default)]
    apps_device: Option<u64>,
}

impl LibraryId {
    // Revalidate the *requested* removable namespace, not just its canonical path.
    // A missing card redirected into another library is not a language-update destination.
    fn check_requested_location(&self, requested: &Path) -> Result<(), StorageError> {
        if !valid_root(requested) || self.root != requested {
            return Err(StorageError::LibraryChanged);
        }
        if let Some(base) = ["/run/media", "/media", "/mnt"].iter().map(Path::new)
            .find(|base| requested.starts_with(base))
            && (!self.mount_point.starts_with(base) || self.mount_point == base
                || !requested.starts_with(&self.mount_point) || !self.canonical.starts_with(&self.mount_point)) {
            return Err(StorageError::LibraryChanged);
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    pub fn canonical_root(&self) -> &Path {
        &self.canonical
    }

    /// A pathname alone cannot establish that rename needs no cross-volume copy.
    /// On Btrfs, different steamapps subvolumes may even report the same mount ID.
    pub fn shares_rename_domain(&self, other: &Self) -> bool {
        self.check_requested_location(&self.root).is_ok()
            && other.check_requested_location(&other.root).is_ok()
            && self.can_restore() && !self.boot.is_empty() && self.boot == other.boot && self.mount != 0
            && self.mount == other.mount && self.unique_mount.is_some() && self.unique_mount == other.unique_mount
            && self.mount_point == other.mount_point && self.device == other.device
            && self.apps_device.is_some() && self.apps_device == other.apps_device
    }

    /// A capacity domain is a live mount, not a root pathname or the rename
    /// domain of an individual Btrfs subvolume. Never use this key for writes.
    pub(crate) fn accounting_mount(&self) -> Option<(String, u64, Option<u64>, PathBuf)> {
        (self.check_requested_location(&self.root).is_ok()
            && !self.boot.is_empty() && self.mount != 0
            && (self.can_restore() || (self.session_only && self.unique_mount.is_none()))
            && self.apps_device.is_some())
            .then(|| (self.boot.clone(), self.mount, self.unique_mount, self.mount_point.clone()))
    }

    /// Kernels without unique mount IDs can recycle a legacy mount ID.
    /// Require an explicit selection on restoring persisted jobs in that case.
    pub fn can_restore(&self) -> bool {
        self.unique_mount.is_some_and(|id| id != 0)
    }

    /// Only the originally displayed path and confirmed directory identities
    /// can authorize the next step. Never "refresh" an old request in place.
    pub fn check(&self, requested: &Path, current: &Self) -> Result<(), StorageError> {
        if !self.can_restore() && !self.session_only {
            return Err(StorageError::ConfirmationRequired);
        }
        // An older saved identity cannot prove which steamapps device it
        // confirmed. Never treat the missing field as matching anything.
        if self.apps_device.is_none() || current.apps_device.is_none() {
            return Err(StorageError::ConfirmationRequired);
        }
        self.check_requested_location(requested)?;
        current.check_requested_location(requested)?;
        if self != current {
            return Err(StorageError::LibraryChanged);
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn rename_budget_and_language_target_require_the_reviewed_volume() {
    let root = Path::new(if cfg!(windows) { "X:/" } else { "/" });
    let mount = root.join("run/media/player/Card");
    let lib = mount.join("Library");
    let id = LibraryId { root: lib.clone(), canonical: lib.clone(), boot: "boot".into(),
        mount: 20, unique_mount: Some(67), session_only: false, mount_point: mount.clone(),
        device: 17, root_inode: 1, apps_inode: 2, apps_device: Some(17) };
    assert!(id.shares_rename_domain(&id));
    assert!(!id.shares_rename_domain(&LibraryId { apps_device: Some(87), ..id.clone() }));
    assert!(!id.shares_rename_domain(&LibraryId { boot: "new".into(), ..id.clone() }));
    assert!(!id.shares_rename_domain(&LibraryId { unique_mount: Some(68), ..id.clone() }));
    assert!(!id.shares_rename_domain(&LibraryId { apps_device: None, ..id.clone() }));
    let legacy = LibraryId { unique_mount: None, ..id.clone() };
    assert!(!legacy.shares_rename_domain(&legacy));
    assert!(id.check_requested_location(&lib).is_ok());
    assert!(id.check_requested_location(&root.join("Internal")).is_err());
    #[cfg(unix)]
    assert!(LibraryId { canonical: root.join("home/internal"), mount_point: root.into(), ..id }
        .check_requested_location(&lib).is_err());
}

#[cfg(test)]
#[test]
fn w52_accounting_mount_is_not_root_or_rename_domain() {
    let root = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("run/media/Card");
    let first = root.join("A");
    let second = root.join("B");
    let a = LibraryId { root: first.clone(), canonical: first, boot: "boot".into(),
        mount: 20, unique_mount: Some(67), session_only: false, mount_point: root,
        device: 17, root_inode: 1, apps_inode: 2, apps_device: Some(17) };
    let b = LibraryId { root: second.clone(), canonical: second,
        root_inode: 3, apps_inode: 4, apps_device: Some(87), ..a.clone() };
    assert!(a.accounting_mount().is_some());
    assert_eq!(a.accounting_mount(), b.accounting_mount());
    assert!(!a.shares_rename_domain(&b));
    assert_ne!(a.accounting_mount(), LibraryId { unique_mount: Some(68), ..b.clone() }.accounting_mount());
    assert_ne!(a.accounting_mount(), LibraryId { boot: "other".into(), ..b.clone() }.accounting_mount());
    assert_eq!(LibraryId { unique_mount: None, session_only: false, ..b }.accounting_mount(), None);
}

#[cfg(test)]
#[test]
fn m47p_aliases_share_the_live_mount_and_cannot_come_back_after_removal() {
    fn id(root: PathBuf, point: PathBuf, legacy: u64, unique: u64, inode: u64) -> LibraryId {
        LibraryId {
            canonical: root.clone(),
            root,
            boot: "synthetic-boot".into(),
            mount: legacy,
            unique_mount: Some(unique),
            session_only: false,
            mount_point: point,
            device: 17,
            root_inode: inode,
            apps_inode: inode + 1,
            apps_device: Some(17),
        }
    }

    let base = Path::new(if cfg!(windows) { "X:/" } else { "/" });
    let sd = base.join("run/media/odin/Card");
    let first = id(sd.join("A"), sd.clone(), 20, 67, 100);
    let second = id(sd.join("B"), sd.clone(), 20, 67, 200);
    let alias = LibraryId { root: sd.join("LibraryAlias"), ..first.clone() };
    let internal = id(base.join("home/odin/Steam"), base.to_owned(), 2, 7, 300);
    assert!(first.accounting_mount().is_some());
    assert_eq!(first.accounting_mount(), second.accounting_mount());
    assert_eq!(first.accounting_mount(), alias.accounting_mount());
    assert_ne!(first.accounting_mount(), internal.accounting_mount());

    let snapshot = ScannedLibraries::default();
    let live = [first.clone(), second.clone(), alias.clone(), internal.clone()]
        .map(|id| (id.root.clone(), Ok(id)));
    assert_eq!(publish_scanned_libraries(&snapshot, 20, &live), 20);
    for (root, receipt) in &live {
        assert_eq!(lookup_scanned_library(&snapshot, root), (receipt.clone(), 20));
    }

    // The enumerator can omit a removed root or return an explicit failure.
    // Both must lose the previous positive identity; the unrelated disk stays.
    let removed = [
        (first.root.clone(), Err(StorageError::Unavailable)),
        (internal.root.clone(), Ok(internal.clone())),
    ];
    assert_eq!(publish_scanned_libraries(&snapshot, 22, &removed), 22);
    assert_eq!(publish_scanned_libraries(&snapshot, 21, &live), 22);
    for root in [&first.root, &second.root, &alias.root] {
        assert_eq!(lookup_scanned_library(&snapshot, root), (Err(StorageError::Unavailable), 22));
    }
    assert_eq!(lookup_scanned_library(&snapshot, &internal.root), (Ok(internal), 22));

    // The same mountpoint, legacy ID, and root path may now denote a new card.
    let replacement = LibraryId { unique_mount: Some(68), ..first.clone() };
    let remounted = [(replacement.root.clone(), Ok(replacement.clone()))];
    assert_eq!(publish_scanned_libraries(&snapshot, 23, &remounted), 23);
    assert_eq!(
        lookup_scanned_library(&snapshot, &first.root),
        (Ok(replacement.clone()), 23)
    );
    assert_ne!(first.accounting_mount(), replacement.accounting_mount());
    assert_eq!(first.check(&first.root, &replacement), Err(StorageError::LibraryChanged));
    assert_eq!(lookup_scanned_library(&snapshot, &alias.root), (Err(StorageError::Unavailable), 23));
}

#[cfg(test)]
#[test]
fn stale_or_invalid_mount_receipts_cannot_authorize_resume_or_rename() {
    let root = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("run/media/EG8Y7");
    let lib = root.join("Library");
    let original = LibraryId { root: lib.clone(), canonical: lib.clone(), boot: "b".into(),
        mount: 73, unique_mount: Some(190), session_only: false, mount_point: root.clone(),
        device: 25, root_inode: 2, apps_inode: 7, apps_device: Some(25) };
    let remounted = LibraryId { unique_mount: Some(191), ..original.clone() };
    assert_eq!(original.check(&lib, &remounted), Err(StorageError::LibraryChanged));
    assert!(!original.shares_rename_domain(&remounted));
    assert!(remounted.check(&lib, &remounted).is_ok()); // new selection only
    let invalid = LibraryId { unique_mount: Some(0), ..original.clone() };
    assert!(!invalid.can_restore());
    assert!(!invalid.shares_rename_domain(&invalid));
    assert_eq!(invalid.check(&lib, &invalid), Err(StorageError::ConfirmationRequired));
    #[cfg(target_os = "linux")]
    {
        let fallback = LibraryId { canonical: PathBuf::from("/home/internal"), mount_point: "/".into(), ..original };
        assert_eq!(fallback.check(&lib, &fallback), Err(StorageError::LibraryChanged));
        assert!(!fallback.shares_rename_domain(&fallback));
    }
}

#[cfg(test)]
#[test]
fn unavailable_disk_and_empty_staging_never_succeed_or_fallback() {
    let internal = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("home/odin/Steam");
    let sd_root = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("run/media/odin/SD/Library");
    for err in [
        StorageError::Unavailable,
        StorageError::ReadOnly,
        StorageError::PermissionDenied,
        StorageError::SpaceUnknown,
        StorageError::Full,
        StorageError::LibraryChanged,
    ] {
        assert_eq!(ensure_no_fallback_target(&sd_root, Err(err), &internal), Err(err));
    }
    assert_eq!(Space { available: 0, allocation_unit: 4096 }.require_staging([], 0), Err(StorageError::Full));
    assert_eq!(Space { available: 8192, allocation_unit: 0 }.require_staging([], 0), Err(StorageError::SpaceUnknown));
}

/// Caller must match an existing installation to its ACF (or the task's
/// own interrupted install) before requesting Existing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameTarget {
    Fresh,
    Existing,
}

impl GameTarget {
    #[cfg(any(target_os = "linux", test))]
    fn check(self, exists: bool) -> Result<(), StorageError> {
        match (self, exists) {
            (Self::Fresh, true) => Err(StorageError::Occupied),
            (Self::Existing, false) => Err(StorageError::GameMissing),
            _ => Ok(()),
        }
    }
}

/// Read-only uninstall postcondition for the exact reviewed game. Never walk the game
/// tree, remove a leftover, or infer success from an absent/remounted library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UninstallResidue {
    pub manifest: bool,
    pub install_dir: bool,
}

pub fn uninstall_residue(library: &Path, app_id: u32, game: &Path) -> Result<UninstallResidue, StorageError> {
    use std::fs;
    let apps = library.join("steamapps");
    let common = apps.join("common");
    let folder = game.file_name().ok_or(StorageError::UnsafeDirectory)?;
    if app_id == 0 || !folder.to_str().is_some_and(crate::is_valid_folder_name)
        || !valid_root(library) || !valid_root(game)
        || game != common.join(folder) || game.parent() != Some(common.as_path()) {
        return Err(StorageError::UnsafeDirectory);
    }
    for dir in common.ancestors() {
        let m = fs::symlink_metadata(dir).map_err(|_| StorageError::Unavailable)?;
        if !m.is_dir() || crate::is_symlink_or_reparse(&m) {
            return Err(StorageError::UnsafeDirectory);
        }
    }
    residue_at(&apps, &common, app_id, folder)
}

/// Reopening a display path can check liveness, but may never furnish the
/// directory used for a mutation. Keep the first pin for the whole transaction.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LibraryId {
    pub(crate) fn uninstall_pin(&self, original: Option<&CheckedLibrary>) -> Result<CheckedLibrary, StorageError> {
        use std::os::unix::fs::MetadataExt;
        if self.boot.is_empty() || self.mount == 0 || self.root_inode == 0 || self.apps_inode == 0 {
            return Err(StorageError::IdentityUnknown);
        }
        self.check(self.root(), &scanned_library(self.root())?)?;
        let live = recheck(self.root(), Some(self))?;
        let common = live.common().ok_or(StorageError::GameMissing)?;
        if let Some(original) = original {
            let identity = |f: &std::fs::File| f.metadata().map(|m| (m.dev(), m.ino()))
                .map_err(|_| StorageError::IdentityUnknown);
            if identity(original.steamapps())? != identity(live.steamapps())?
                || identity(original.common().ok_or(StorageError::GameMissing)?)? != identity(common)? {
                return Err(StorageError::LibraryChanged);
            }
        }
        Ok(live)
    }
}

/// Check the manifest and folder relative to the exact reviewed directories, not
/// names that could temporarily resolve on a different card between rechecks.
#[cfg(target_os = "linux")]
pub fn uninstall_residue_selected(selection: &LibraryId, app_id: u32, game: &Path)
    -> Result<UninstallResidue, StorageError>
{
    use std::os::fd::AsRawFd;
    let library = selection.root();
    let pin = recheck(library, Some(selection))?;
    let folder = game.file_name().ok_or(StorageError::UnsafeDirectory)?;
    if app_id == 0 || !folder.to_str().is_some_and(crate::is_valid_folder_name)
        || !valid_root(library) || game.parent() != Some(library.join("steamapps/common").as_path()) {
        return Err(StorageError::UnsafeDirectory);
    }
    let fd = |f: &std::fs::File| PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
    let first_common = pin.common().ok_or(StorageError::Unavailable)?;
    let residue = residue_at(&fd(pin.steamapps()), &fd(first_common), app_id, folder)?;
    // The card can be remounted or steamapps/common replaced between the
    // ACF lookup and directory lookup. Confirm on a second pinned view.
    let now = recheck(library, Some(selection))?;
    let now_common = now.common().ok_or(StorageError::Unavailable)?;
    use std::os::unix::fs::MetadataExt;
    let identity = |f: &std::fs::File| f.metadata().map(|m| (m.dev(), m.ino()))
        .map_err(|_| StorageError::Unavailable);
    if identity(first_common)? != identity(now_common)? {
        return Err(StorageError::LibraryChanged);
    }
    let checked = residue_at(&fd(now.steamapps()), &fd(now_common), app_id, folder)?;
    if residue != checked {
        return Err(StorageError::LibraryChanged);
    }
    Ok(checked)
}

fn residue_at(apps: &Path, common: &Path, app_id: u32, folder: &std::ffi::OsStr) -> Result<UninstallResidue, StorageError> {
    let present = |p: &Path| match std::fs::symlink_metadata(p) {
        Ok(_) => Ok(true), // A dangling link or replacement is residue. Do not follow it.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(StorageError::Unavailable),
    };
    Ok(UninstallResidue {
        manifest: present(&apps.join(format!("appmanifest_{app_id}.acf")))?,
        install_dir: present(&common.join(folder))?,
    })
}

#[cfg(test)]
#[test]
fn uninstall_residue_is_read_only_and_never_scans_a_neighbour_or_an_absent_card() {
    let suffix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let temp = std::env::temp_dir().join(format!("aurora-residue-{}-{suffix}", std::process::id()));
    std::fs::create_dir(&temp).unwrap();
    let lib = temp.canonicalize().unwrap();
    let common = lib.join("steamapps/common");
    let game = common.join("Selected");
    let neighbour = common.join("Other/slots/01.save");
    let external = lib.join("steamapps/compatdata/91/save");
    for path in [&neighbour, &external] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"untouched").unwrap();
    }
    let manifest = lib.join("steamapps/appmanifest_91.acf");
    std::fs::write(&manifest, b"residual fixture").unwrap();
    let check = || uninstall_residue(&lib, 91, &game).unwrap();
    assert_eq!(check(), UninstallResidue { manifest: true, install_dir: false });
    std::fs::create_dir(&game).unwrap();
    let save = game.join("leftover.save");
    std::fs::write(&save, b"do not delete").unwrap();
    assert_eq!(check(), UninstallResidue { manifest: true, install_dir: true });
    std::fs::remove_file(&manifest).unwrap();
    assert_eq!(check(), UninstallResidue { manifest: false, install_dir: true });
    assert_eq!(std::fs::read(&save).unwrap(), b"do not delete");
    assert!(uninstall_residue(&lib, 0, &game).is_err());
    assert!(uninstall_residue(&lib, 91, &external).is_err());
    assert!(uninstall_residue(&lib.join("missing"), 91, &lib.join("missing/steamapps/common/Selected")).is_err());
    std::fs::rename(&game, common.join("user-kept")).unwrap(); // simulate a completed removal
    assert_eq!(check(), UninstallResidue { manifest: false, install_dir: false });
    for path in [&neighbour, &external] { assert_eq!(std::fs::read(path).unwrap(), b"untouched"); }
    std::fs::remove_dir_all(temp).unwrap(); // only the exclusively-created synthetic library
}

/// Keep failures structured so the caller can localize the reason and retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StorageError {
    #[error("A download is in progress")]
    DownloadBusy,
    #[error("The selected library is unavailable")]
    Unavailable,
    #[error("The original game folder is unavailable")]
    GameMissing,
    #[error("The installation folder already exists")]
    Occupied,
    #[error("The target directory is unsafe or redirected")]
    UnsafeDirectory,
    #[error("Confirm the installation location before continuing")]
    ConfirmationRequired,
    #[error("Cannot identify the selected storage device")]
    IdentityUnknown,
    #[error("The selected library or mount changed. Select it again")]
    LibraryChanged,
    #[error("The filesystem is read-only")]
    ReadOnly,
    #[error("Permission denied for the selected directory")]
    PermissionDenied,
    #[error("Cannot determine available space on the selected drive")]
    SpaceUnknown,
    #[error("No space available on the selected drive")]
    Full,
    #[error("The required space is unknown")]
    SizeUnknown,
    #[error("The required space is too large")]
    SizeOverflow,
    #[error("Insufficient space: need {required} bytes, {available} available")]
    Insufficient { required: u64, available: u64 },
}

/// Available bytes for the process, not total free bytes (may include
/// privileged reserves). One instance per filesystem, never sum across drives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Space {
    pub available: u64,
    pub allocation_unit: u64,
}

impl Space {
    #[cfg(any(target_os = "linux", test))]
    fn from_probe(result: std::io::Result<(u64, u64)>) -> Result<Self, StorageError> {
        match result {
            Ok((available, unit)) => Self::measured(available, unit),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(StorageError::PermissionDenied),
            Err(e) if e.kind() == std::io::ErrorKind::ReadOnlyFilesystem => Err(StorageError::ReadOnly),
            Err(_) => Err(StorageError::SpaceUnknown),
        }
    }

    /// A failed capacity probe must never be converted to zero or old data.
    pub fn measured(available: u64, allocation_unit: u64) -> Result<Self, StorageError> {
        if allocation_unit == 0 {
            return Err(StorageError::SpaceUnknown);
        }
        Ok(Self { available, allocation_unit })
    }

    /// Compare a known *additional peak*, including temporary files and
    /// metadata. An unknown estimate never means zero bytes.
    pub fn require_peak(self, required: Option<u64>) -> Result<(), StorageError> {
        if self.allocation_unit == 0 {
            return Err(StorageError::SpaceUnknown);
        }
        if self.available == 0 {
            return Err(StorageError::Full);
        }
        let required = required.ok_or(StorageError::SizeUnknown)?;
        if required > self.available {
            return Err(StorageError::Insufficient { required, available: self.available });
        }
        Ok(())
    }

    /// Use the final list of files the installer must rewrite after conflict
    /// resolution and verified skips. Each full .sirpart coexists with its old
    /// file until commit. No credit for old files, sparse lengths or old chunks.
    /// Reserve is a separate, already block-rounded byte allowance for metadata.
    pub fn require_staging(self, files: impl IntoIterator<Item = u64>, reserve: u64) -> Result<u64, StorageError> {
        let unit = self.allocation_unit;
        if unit == 0 {
            return Err(StorageError::SpaceUnknown);
        }
        let mut peak = reserve;
        for size in files {
            let bytes = size.div_ceil(unit).checked_mul(unit).ok_or(StorageError::SizeOverflow)?;
            peak = peak.checked_add(bytes).ok_or(StorageError::SizeOverflow)?;
        }
        self.require_peak(Some(peak))?;
        Ok(peak)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use linux::{BackupFolder, register_restore_library};
