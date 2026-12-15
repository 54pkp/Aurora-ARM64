use super::{GameTarget, LibraryId, Space, StorageError, mount, valid_root};
use std::ffi::{OsString, c_char, c_int};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

fn io_error(e: io::Error) -> StorageError {
    match e.kind() {
        io::ErrorKind::PermissionDenied => StorageError::PermissionDenied,
        io::ErrorKind::ReadOnlyFilesystem => StorageError::ReadOnly,
        io::ErrorKind::NotADirectory => StorageError::UnsafeDirectory,
        _ => StorageError::Unavailable,
    }
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

struct Directory {
    file: File,
    mount: u64,
    device: u64,
    inode: u64,
    subvolumes: bool,
}

impl Directory {
    /// Only the user-facing root can be an alias. For library children check
    /// both the entry and the opened object, including unexpected bind mounts.
    fn open(path: &Path, canonical: &Path) -> Result<Option<Self>, StorageError> {
        let entry = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => return Err(StorageError::UnsafeDirectory),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
        };
        // O_PATH pins the directory without opening a substituted device or FIFO for I/O.
        const O_PATH: c_int = 0o10000000;
        let file = File::options().read(true).custom_flags(O_PATH).open(path).map_err(io_error)?;
        let meta = file.metadata().map_err(io_error)?;
        mount::check_directory(
            entry.is_dir().then(|| (entry.dev(), entry.ino())),
            meta.is_dir().then(|| (meta.dev(), meta.ino())),
            canonical,
            &fs::read_link(fd_path(&file)).map_err(|_| StorageError::IdentityUnknown)?,
        )?;
        let info = fs::read(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(|_| StorageError::IdentityUnknown)?;
        Ok(Some(Self { file, mount: mount::fd_mount_id(&info)?, device: meta.dev(), inode: meta.ino(), subvolumes: false }))
    }

    fn child(&self, name: &str, canonical: &Path) -> Result<Option<Self>, StorageError> {
        let child = self.read_child(name, canonical)?;
        if let Some(dir) = &child {
            dir.writable()?;
        }
        Ok(child)
    }

    fn read_child(&self, name: &str, canonical: &Path) -> Result<Option<Self>, StorageError> {
        let mut child = Self::open(&fd_path(&self.file).join(name), &canonical.join(name))?;
        if let Some(child) = &mut child {
            mount::check_child((self.mount, self.device), (child.mount, child.device), self.subvolumes)?;
            child.subvolumes = self.subvolumes;
        }
        Ok(child)
    }

    /// Ask the kernel about effective access, including ACLs. No write probe.
    fn writable(&self) -> Result<(), StorageError> {
        unsafe extern "C" {
            fn faccessat(dirfd: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int;
        }
        const AT_EACCESS: c_int = 0x200;
        const WRITE_AND_SEARCH: c_int = 2 | 1;
        // SAFETY: the FD remains open and "." is a static NUL-terminated string.
        if unsafe { faccessat(self.file.as_raw_fd(), c".".as_ptr(), WRITE_AND_SEARCH, AT_EACCESS) } == 0 {
            Ok(())
        } else {
            Err(io_error(io::Error::last_os_error()))
        }
    }
}

/// Linux 6.8 added non-recycled mount IDs. Older kernels may ignore this
/// request, so a traditional mnt_id alone must not auto-resume a saved job.
#[cfg(target_env = "gnu")]
fn unique_mount(file: &File) -> Option<u64> {
    // Linux's fixed 256-byte statx ABI. Only stx_mask and stx_mnt_id are read.
    #[repr(C, align(8))]
    struct Statx {
        mask: u32,
        unused: [u8; 140],
        mount_id: u64,
        rest: [u8; 104],
    }
    const _: () = assert!(std::mem::size_of::<Statx>() == 256 && std::mem::offset_of!(Statx, mount_id) == 144);
    unsafe extern "C" {
        fn statx(fd: c_int, path: *const c_char, flags: c_int, mask: u32, buf: *mut Statx) -> c_int;
    }
    const AT_EMPTY_PATH: c_int = 0x1000;
    const UNIQUE: u32 = 0x4000;
    let mut buf = Statx { mask: 0, unused: [0; 140], mount_id: 0, rest: [0; 104] };
    // SAFETY: live descriptor, static empty C string and aligned writable statx record.
    let rc = unsafe { statx(file.as_raw_fd(), c"".as_ptr(), AT_EMPTY_PATH, UNIQUE, &mut buf) };
    (rc == 0 && buf.mask & UNIQUE != 0 && buf.mount_id != 0).then_some(buf.mount_id)
}

/// Preview only: never replace a saved ID with a fresh preview automatically.
/// If the picker advertises a particular removable mount, pass its actual
/// mount point. A stale directory on the parent filesystem must not qualify.
pub fn preview(root: &Path, expected_mount: Option<&Path>) -> Result<(LibraryId, Space), StorageError> {
    let (id, apps) = identify(root)?;
    mount::check_location(&id.canonical, &id.mount_point, expected_mount)?;
    let (space, _) = inspect(&id, &apps)?;
    Ok((id, space))
}

/// Repeat before starting/resuming a task, publishing manifests and cleanup.
/// A legacy path with no identity always requires explicit selection.
pub fn recheck(root: &Path, expected: Option<&LibraryId>) -> Result<CheckedLibrary, StorageError> {
    let expected = expected.ok_or(StorageError::ConfirmationRequired)?;
    let (id, apps) = identify(root)?;
    expected.check(root, &id)?;
    mount::check_location(&id.canonical, &id.mount_point, Some(expected.mount_point()))?;
    let (space, common) = inspect(&id, &apps)?;
    Ok(CheckedLibrary { id, apps, common, space })
}

fn identify(root: &Path) -> Result<(LibraryId, Directory), StorageError> {
    let (id, apps) = read_identity(root, mount::Access::Write)?;
    apps.writable()?;
    Ok((id, apps))
}

fn read_identity(root: &Path, access: mount::Access) -> Result<(LibraryId, Directory), StorageError> {
    if !valid_root(root) {
        return Err(StorageError::UnsafeDirectory);
    }
    let canonical = fs::canonicalize(root).map_err(io_error)?;
    let mut base = Directory::open(&canonical, &canonical)?.ok_or(StorageError::Unavailable)?;
    let table = fs::read("/proc/self/mountinfo").map_err(|_| StorageError::IdentityUnknown)?;
    let entry = mount::mount_entry(&table, base.mount, access)?;
    let subvolumes = entry.subvolumes();
    let mount_point = PathBuf::from(OsString::from_vec(entry.point));
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|_| StorageError::IdentityUnknown)?;
    if boot.trim().is_empty() || !canonical.starts_with(&mount_point) {
        return Err(StorageError::IdentityUnknown);
    }
    base.subvolumes = subvolumes;
    let apps = base.read_child("steamapps", &canonical)?.ok_or(StorageError::Unavailable)?;
    #[cfg(target_env = "gnu")]
    let unique_mount = unique_mount(&base.file);
    #[cfg(not(target_env = "gnu"))]
    let unique_mount = None;
    let id = LibraryId {
        root: root.to_owned(),
        canonical,
        boot: boot.trim().to_owned(),
        mount: base.mount,
        unique_mount,
        session_only: unique_mount.is_none(),
        mount_point,
        device: base.device,
        root_inode: base.inode,
        apps_inode: apps.inode,
        apps_device: Some(apps.device),
    };
    Ok((id, apps))
}

// Play only needs existing directories. Keep writable discovery, installer
// probes and all checks for mutation separate from this path.
#[cfg(target_arch = "aarch64")]
impl LibraryId {
    pub fn for_launch(root: &Path) -> Result<Self, StorageError> {
        let (id, _) = read_identity(root, mount::Access::Launch)?;
        mount::check_location(&id.canonical, &id.mount_point, None)?;
        Ok(id)
    }

    pub fn check_launch(&self, install_dir: &Path) -> Result<(), StorageError> {
        let folder = install_dir.file_name().and_then(|s| s.to_str())
            .filter(|s| crate::is_valid_folder_name(s))
            .ok_or(StorageError::UnsafeDirectory)?;
        if install_dir != self.root.join("steamapps/common").join(folder) {
            return Err(StorageError::UnsafeDirectory);
        }
        let (current, apps) = read_identity(&self.root, mount::Access::Launch)?;
        self.check(&self.root, &current)?;
        mount::check_location(&current.canonical, &current.mount_point, Some(&self.mount_point))?;
        let parent = current.canonical.join("steamapps");
        let common = apps.read_child("common", &parent)?.ok_or(StorageError::GameMissing)?;
        let _game = common.read_child(folder, &parent.join("common"))?.ok_or(StorageError::GameMissing)?;
        // A mount can change during the directory walk.
        self.check(&self.root, &Self::for_launch(&self.root)?)
    }
}

fn inspect(id: &LibraryId, apps: &Directory) -> Result<(Space, Option<Directory>), StorageError> {
    // A freshly registered library can lack common, but never steamapps.
    let parent = id.canonical.join("steamapps");
    let common = apps.child("common", &parent)?;
    let space = Space::from_probe(fs4::statvfs(fd_path(&apps.file)).map(|s| (s.available_space(), s.allocation_granularity())))?;
    // A mount, directory or root alias can change during the slow probe.
    let (again, _) = identify(&id.root)?;
    id.check(&id.root, &again)?;
    let current = apps.child("common", &parent)?;
    let identity = |d: &Option<Directory>| d.as_ref().map(|d| (d.mount, d.device, d.inode));
    mount::check_reopened_directory(identity(&common), identity(&current))?;
    Ok((space, current))
}

/// Keeps the checked steamapps directory pinned. Use the FD-relative anchor
/// for short-lived I/O only. Never persist it as the library's display path.
#[must_use = "keep directory handles alive through writes and cleanup"]
pub struct CheckedLibrary {
    id: LibraryId,
    apps: Directory,
    common: Option<Directory>,
    space: Space,
}

impl CheckedLibrary {
    pub fn space(&self) -> Space {
        self.space
    }

    pub fn steamapps(&self) -> &File {
        &self.apps.file
    }

    pub fn common(&self) -> Option<&File> {
        self.common.as_ref().map(|d| &d.file)
    }

    /// Return a pinned handle for an existing game, or None for a vacant
    /// destination. Fresh creation must still be exclusive and FD-relative.
    pub fn check_game(&self, folder: &str, target: GameTarget) -> Result<Option<File>, StorageError> {
        if !crate::is_valid_folder_name(folder) {
            return Err(StorageError::UnsafeDirectory);
        }
        let game = match &self.common {
            Some(common) => common.child(folder, &self.id.canonical.join("steamapps/common"))?,
            None => None,
        };
        target.check(game.is_some())?;
        Ok(game.map(|d| d.file))
    }
}

/// Only after the user explicitly picks an existing folder. Never create a
/// missing parent or update Steam's libraryfolders.vdf.
#[cfg(target_arch = "aarch64")]
pub fn register_restore_library(root: &Path) -> Result<LibraryId, StorageError> {
    if !valid_root(root) {
        return Err(StorageError::UnsafeDirectory);
    }
    let canonical = fs::canonicalize(root).map_err(io_error)?;
    let mut base = Directory::open(&canonical, &canonical)?.ok_or(StorageError::Unavailable)?;
    let table = fs::read("/proc/self/mountinfo").map_err(|_| StorageError::IdentityUnknown)?;
    let entry = mount::mount_entry(&table, base.mount, mount::Access::Write)?;
    let subvolumes = entry.subvolumes();
    let point = PathBuf::from(OsString::from_vec(entry.point));
    mount::check_location(&canonical, &point, None)?;
    base.subvolumes = subvolumes;
    let mut apps = base.child("steamapps", &canonical)?;
    if apps.is_none() {
        base.writable()?;
        fs::create_dir(fd_path(&base.file).join("steamapps")).map_err(io_error)?;
        apps = base.child("steamapps", &canonical)?;
    }
    let (id, _) = preview(root, Some(&point))?;
    if id.canonical != canonical
        || id.mount != base.mount
        || id.device != base.device
        || id.root_inode != base.inode
        || apps.as_ref().is_none_or(|a| id.apps_inode != a.inode || id.apps_device != Some(a.device))
    {
        return Err(StorageError::LibraryChanged);
    }
    crate::remember_install_location(&id)?;
    Ok(id)
}

/// Keep the chosen directory open through publication, including across remounts.
#[cfg(target_arch = "aarch64")]
#[derive(Clone, Debug)]
pub struct BackupFolder {
    root: PathBuf,
    dir: std::sync::Arc<File>,
}

#[cfg(target_arch = "aarch64")]
impl BackupFolder {
    pub fn select(root: &Path) -> Result<Self, StorageError> {
        if !valid_root(root) {
            return Err(StorageError::UnsafeDirectory);
        }
        let canonical = fs::canonicalize(root).map_err(io_error)?;
        let mut base = Directory::open(&canonical, &canonical)?.ok_or(StorageError::Unavailable)?;
        let table = fs::read("/proc/self/mountinfo").map_err(|_| StorageError::IdentityUnknown)?;
        let entry = mount::mount_entry(&table, base.mount, mount::Access::Write)?;
        let subvolumes = entry.subvolumes();
        let point = PathBuf::from(OsString::from_vec(entry.point));
        mount::check_location(&canonical, &point, None)?;
        base.subvolumes = subvolumes;
        base.writable()?;
        Ok(Self { root: root.to_owned(), dir: std::sync::Arc::new(base.file) })
    }

    pub(crate) fn destination(&self, dest: &Path) -> Result<PathBuf, StorageError> {
        if dest.parent() != Some(self.root.as_path()) {
            return Err(StorageError::UnsafeDirectory);
        }
        let name = dest.file_name().ok_or(StorageError::UnsafeDirectory)?;
        let current = Self::select(&self.root)?;
        let identity = |file: &File| -> Result<_, StorageError> {
            let m = file.metadata().map_err(io_error)?;
            let info = fs::read(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(io_error)?;
            Ok((mount::fd_mount_id(&info)?, m.dev(), m.ino()))
        };
        if identity(&self.dir)? != identity(&current.dir)? {
            return Err(StorageError::LibraryChanged);
        }
        Ok(fd_path(&self.dir).join(name))
    }
}
