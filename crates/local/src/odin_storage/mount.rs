//! Linux procfs parsing, also exercised on non-Linux test hosts.
//! Resolve the mount by an open directory's mnt_id, never by string prefix.
use super::StorageError::{self, IdentityUnknown, ReadOnly};
use std::path::Path;

pub(super) fn fd_mount_id(fdinfo: &[u8]) -> Result<u64, StorageError> {
    let mut ids = fdinfo.split(|&b| b == b'\n').filter_map(|line| line.strip_prefix(b"mnt_id:"));
    let value = ids.next().ok_or(IdentityUnknown)?.trim_ascii();
    if ids.next().is_some() {
        return Err(IdentityUnknown);
    }
    number(value)
}

fn number(field: &[u8]) -> Result<u64, StorageError> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return Err(IdentityUnknown);
    }
    std::str::from_utf8(field).ok().and_then(|s| s.parse().ok()).ok_or(IdentityUnknown)
}

fn unescape(field: &[u8]) -> Result<Vec<u8>, StorageError> {
    if !field.starts_with(b"/") || field.contains(&0) {
        return Err(IdentityUnknown);
    }
    let mut bytes = field.iter().copied();
    let mut result = Vec::with_capacity(field.len());
    while let Some(b) = bytes.next() {
        result.push(if b == b'\\' {
            match (bytes.next(), bytes.next(), bytes.next()) {
                (Some(b'0'), Some(b'4'), Some(b'0')) => b' ',
                (Some(b'0'), Some(b'1'), Some(b'1')) => b'\t',
                (Some(b'0'), Some(b'1'), Some(b'2')) => b'\n',
                (Some(b'1'), Some(b'3'), Some(b'4')) => b'\\',
                _ => return Err(IdentityUnknown),
            }
        } else {
            b
        });
    }
    Ok(result)
}

fn writable(options: &[u8]) -> Result<(), StorageError> {
    let mut rw = false;
    for option in options.split(|&c| c == b',') {
        match option {
            b"ro" => return Err(ReadOnly),
            b"rw" => rw = true,
            _ => {}
        }
    }
    if rw { Ok(()) } else { Err(IdentityUnknown) }
}

// realpath and st_dev do not identify a bind mount. Refuse a separate mount
// under a moved tree or between steamapps and one of the affected entries.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn check_move_paths(table: &[u8], apps: &[u8], paths: &[&[u8]]) -> Result<(), StorageError> {
    fn beneath(path: &[u8], root: &[u8]) -> bool {
        path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with(b"/"))
    }
    let mut found = false;
    for line in table.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        let field = line.split(|&b| b == b' ').nth(4).ok_or(IdentityUnknown)?;
        let at = unescape(field)?;
        if beneath(&at, apps) && paths.iter().any(|p| beneath(&at, p) || beneath(p, &at)) {
            return Err(StorageError::LibraryChanged);
        }
        found |= beneath(apps, &at) || at == b"/";
    }
    if found { Ok(()) } else { Err(IdentityUnknown) }
}

#[test]
fn move_refuses_nested_mounts_without_rejecting_neighbours() {
    let apps = b"/lib/steamapps";
    let paths: &[&[u8]] = &[b"/lib/steamapps/common/A B", b"/lib/steamapps/workshop/content/7"];
    let boundary = "1 1 0:2 / / rw - ext4 disk rw\n";
    let check = |point: &str| {
        let table = format!("{boundary}2 1 0:2 /saves {point} rw - ext4 disk rw\n");
        check_move_paths(table.as_bytes(), apps, paths)
    };
    assert_eq!(check(r"/lib/steamapps/common/A\040B/saves"), Err(StorageError::LibraryChanged));
    assert_eq!(check("/lib/steamapps/workshop"), Err(StorageError::LibraryChanged));
    assert_eq!(check("/lib/steamapps/workshop/content/7"), Err(StorageError::LibraryChanged));
    assert!(check(r"/lib/steamapps/common/A\040B2/saves").is_ok());
    assert!(check("/lib/steamapps/workshop/content/70").is_ok());
    assert_eq!(check_move_paths(b"", apps, paths), Err(IdentityUnknown));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Access {
    Write,
    Launch,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct MountEntry {
    pub(super) point: Vec<u8>,
    pub(super) fs_type: Vec<u8>,
}

impl MountEntry {
    /// Btrfs subvolumes inside one mount can report different `st_dev`
    /// values. Every other kind of nested path has its own mount ID.
    pub(super) fn subvolumes(&self) -> bool {
        self.fs_type == b"btrfs"
    }
}

fn launch_access(options: &[u8]) -> Result<(), StorageError> {
    let mut modes = options.split(|&c| c == b',').filter(|&s| s == b"ro" || s == b"rw");
    if modes.next().is_some() && modes.next().is_none() { Ok(()) } else { Err(IdentityUnknown) }
}

pub(super) fn mount_entry(table: &[u8], id: u64, access: Access) -> Result<MountEntry, StorageError> {
    match access {
        Access::Write => parse_mount(table, id, writable),
        Access::Launch => parse_mount(table, id, launch_access),
    }
}

/// A disconnected mount can still have open handles. Require its entry to
/// remain visible, and check both the mount and the superblock flags.
#[cfg(test)]
pub(super) fn mount_point(table: &[u8], id: u64) -> Result<Vec<u8>, StorageError> {
    Ok(mount_entry(table, id, Access::Write)?.point)
}

#[cfg(test)]
#[test]
fn launch_mount_accepts_read_only_without_relaxing_writes() {
    for (mount, backing) in [("ro", "rw"), ("rw", "ro"), ("ro", "ro")] {
        let line = format!("7 1 8:1 / /mnt/card {mount},nodev - ext4 /dev/test {backing}");
        assert_eq!(mount_entry(line.as_bytes(), 7, Access::Launch).unwrap().point, b"/mnt/card");
        assert_eq!(mount_point(line.as_bytes(), 7), Err(ReadOnly));
    }
    for flags in ["nodev", "rw,ro", "ro,ro"] {
        let line = format!("7 1 8:1 / /mnt/card {flags} - ext4 /dev/test rw");
        assert_eq!(mount_entry(line.as_bytes(), 7, Access::Launch).map(|_| ()), Err(IdentityUnknown));
    }
}

fn parse_mount(
    table: &[u8], id: u64, check_access: fn(&[u8]) -> Result<(), StorageError>,
) -> Result<MountEntry, StorageError> {
    let mut result = None;
    for line in table.split(|&c| c == b'\n') {
        let mut fields = line.split(|&c| c == b' ');
        if fields.next().and_then(|f| number(f).ok()) != Some(id) {
            continue;
        }
        if result.is_some() {
            return Err(IdentityUnknown);
        }
        number(fields.next().ok_or(IdentityUnknown)?)?;
        let mut device = fields.next().ok_or(IdentityUnknown)?.split(|&b| b == b':');
        number(device.next().ok_or(IdentityUnknown)?)?;
        number(device.next().ok_or(IdentityUnknown)?)?;
        if device.next().is_some() {
            return Err(IdentityUnknown);
        }
        unescape(fields.next().ok_or(IdentityUnknown)?)?;
        let point = unescape(fields.next().ok_or(IdentityUnknown)?)?;
        check_access(fields.next().ok_or(IdentityUnknown)?)?;
        if !fields.any(|f| f == b"-") {
            return Err(IdentityUnknown);
        }
        // fs_type, mount_source, super_options
        let fs_type = fields.next().filter(|f| !f.is_empty() && !f.contains(&0)).ok_or(IdentityUnknown)?.to_vec();
        fields.next().filter(|f| !f.is_empty()).ok_or(IdentityUnknown)?;
        check_access(fields.next().ok_or(IdentityUnknown)?)?;
        result = Some(MountEntry { point, fs_type });
    }
    result.ok_or(IdentityUnknown)
}

/// A previously used removable path can still contain steamapps on the
/// underlying disk. Do not treat a parent filesystem (including `/`, `/run`,
/// or a tmpfs mounted directly on `/run/media`, `/media`, or `/mnt`) as a
/// removable SD card mount.
pub(super) fn check_location(canonical: &Path, point: &Path, expected: Option<&Path>) -> Result<(), StorageError> {
    if !canonical.starts_with(point) || expected.is_some_and(|mount| mount != point) {
        return Err(StorageError::LibraryChanged);
    }
    for base in ["/run/media", "/media", "/mnt"] {
        let base_path = Path::new(base);
        if canonical.starts_with(base_path) && (!point.starts_with(base_path) || point == base_path) {
            return Err(StorageError::Unavailable);
        }
    }
    Ok(())
}

/// Compare lstat without following a link to fstat on the pinned handle.
/// The resolved name also catches an alias redirected between operations.
pub(super) fn check_directory(
    entry: Option<(u64, u64)>,
    opened: Option<(u64, u64)>,
    expected: &Path,
    resolved: &Path,
) -> Result<(), StorageError> {
    if entry.is_none() {
        return Err(StorageError::UnsafeDirectory);
    }
    if entry != opened || expected != resolved {
        return Err(StorageError::LibraryChanged);
    }
    Ok(())
}

/// Re-opening the same directory must produce the same mount, device and
/// inode. Btrfs subvolumes on one mount can share inode 256 while reporting a
/// different `st_dev`, so comparing inode alone would miss a swapped subvolume.
pub(super) fn check_reopened_directory(
    before: Option<(u64, u64, u64)>,
    after: Option<(u64, u64, u64)>,
) -> Result<(), StorageError> {
    if before == after { Ok(()) } else { Err(StorageError::LibraryChanged) }
}

/// A child must stay on the parent's mount. Btrfs subvolumes are the one
/// case where one mount can report different `st_dev` values; a bind mount or
/// another filesystem has its own mount ID and stays rejected.
pub(super) fn check_child(parent: (u64, u64), child: (u64, u64), subvolumes: bool) -> Result<(), StorageError> {
    if parent.0 == child.0 && (parent.1 == child.1 || subvolumes) {
        Ok(())
    } else {
        Err(StorageError::LibraryChanged)
    }
}
