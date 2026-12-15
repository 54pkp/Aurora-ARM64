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

/// A disconnected mount can still have open handles. Require its entry to
/// remain visible, and check both the mount and the superblock flags.
pub(super) fn mount_point(table: &[u8], id: u64) -> Result<Vec<u8>, StorageError> {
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
        result = Some(unescape(fields.next().ok_or(IdentityUnknown)?)?);
        writable(fields.next().ok_or(IdentityUnknown)?)?;
        if !fields.any(|f| f == b"-") {
            return Err(IdentityUnknown);
        }
        // fs_type, mount_source, super_options
        for _ in 0..2 {
            fields.next().filter(|f| !f.is_empty()).ok_or(IdentityUnknown)?;
        }
        writable(fields.next().ok_or(IdentityUnknown)?)?;
    }
    result.ok_or(IdentityUnknown)
}

/// A previously used removable path can still contain steamapps on the
/// underlying disk. Do not treat a parent filesystem as a removable mount.
pub(super) fn check_location(canonical: &Path, point: &Path, expected: Option<&Path>) -> Result<(), StorageError> {
    if !canonical.starts_with(point) || expected.is_some_and(|mount| mount != point) {
        return Err(StorageError::LibraryChanged);
    }
    for base in ["/run/media", "/media", "/mnt"] {
        if canonical.starts_with(base) && !point.starts_with(base) {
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

/// st_dev alone does not distinguish a bind mount on the same device.
pub(super) fn check_child(parent: (u64, u64), child: (u64, u64)) -> Result<(), StorageError> {
    if parent == child { Ok(()) } else { Err(StorageError::LibraryChanged) }
}
