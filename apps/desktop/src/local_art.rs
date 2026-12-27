//! A narrow, registered loader for art Aurora owns. The opaque URI is a
//! compatibility token (the existing Steam UI uses file:// to recognize local
//! art), never a path to open. Untrusted URLs cannot register files.
//!
//! Adapted from Aurora MIT rc8 commit 527a93d8892ee52711287db82c084352620f7c71.
//! Copyright (c) 2026 SteamInRust contributors. MIT License; see repository LICENSE.

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError};
use std::{
    collections::{HashMap, VecDeque, hash_map::RandomState},
    fs::{File, Metadata},
    hash::BuildHasher,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const PREFIX: &str = "file:///aurora-local-art/";

#[derive(Clone, Hash, PartialEq, Eq)]
struct Registered {
    path: PathBuf,
    app: model::AppId,
    kind: &'static str,
    ext: &'static str,
    stamp: Fingerprint,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(any(unix, windows))]
    identity: (u64, u64),
}

#[derive(Default)]
struct Registry {
    entries: HashMap<String, Registered>,
    order: VecDeque<String>,
}
static KNOWN: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
static TOKEN_A: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static TOKEN_B: LazyLock<RandomState> = LazyLock::new(RandomState::new);

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "untrusted artwork")
}

fn approved_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "capsule" => Some("capsule"),
        "hero" => Some("hero"),
        "logo" => Some("logo"),
        _ => None,
    }
}

fn approved_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("png"),
        "jpeg" => Some("jpeg"),
        "jpg" => Some("jpg"),
        "webp" => Some("webp"),
        _ => None,
    }
}

fn matches_magic(ext: &str, header: &[u8]) -> bool {
    match ext {
        "png" => header.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => header.starts_with(b"\xff\xd8\xff"),
        "webp" => header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP",
        _ => false,
    }
}

fn fingerprint(file: &File) -> io::Result<Fingerprint> {
    let meta: Metadata = file.metadata()?;
    if !meta.is_file() || local::is_symlink_or_reparse(&meta)
        || meta.len() == 0 || meta.len() > MAX_BYTES
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(invalid());
    }
    Ok(Fingerprint {
        len: meta.len(),
        modified: meta.modified()?,
        created: meta.created().ok(),
        #[cfg(unix)]
        identity: (meta.dev(), meta.ino()),
        #[cfg(windows)]
        identity: windows_identity(file)?,
    })
}

// Walk every directory descriptor on the production Linux path. A symlink
// substituted between checks cannot retarget an open to a different parent.
#[cfg(target_os = "linux")]
fn secure_open(path: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt};

    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let mut dir = File::open("/")?;
    while let Some(Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes()).map_err(|_| invalid())?;
        let last = parts.peek().is_none();
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC |
            if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
        // SAFETY: the directory descriptor and CString outlive this call;
        // O_CREAT is not passed and an owned descriptor is returned on success.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let next = unsafe { File::from_raw_fd(fd) };
        if last {
            return Ok(next);
        }
        dir = next;
    }
    Err(invalid())
}

#[cfg(windows)]
#[repr(C)]
struct HandleFileInfo {
    attributes: u32, creation: [u32; 2], access: [u32; 2], write: [u32; 2],
    volume: u32, size_high: u32, size_low: u32, links: u32, index_high: u32, index_low: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut HandleFileInfo) -> i32;
    fn GetFinalPathNameByHandleW(handle: *mut std::ffi::c_void, path: *mut u16, len: u32, flags: u32) -> u32;
}

#[cfg(windows)]
fn windows_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    let mut info = std::mem::MaybeUninit::<HandleFileInfo>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(invalid());
    }
    // The Win32 call initializes the complete BY_HANDLE_FILE_INFORMATION on success.
    let info = unsafe { info.assume_init() };
    if info.links != 1 {
        return Err(invalid());
    }
    Ok((u64::from(info.volume), (u64::from(info.index_high) << 32) | u64::from(info.index_low)))
}

#[cfg(windows)]
fn secure_open(path: &Path) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use std::path::Prefix;

    // Reject UNC, extended/device names and mapped network drives before
    // querying the filesystem. The configured Aurora root must be local.
    let Some(Component::Prefix(prefix)) = path.components().next() else { return Err(invalid()) };
    let Prefix::Disk(letter) = prefix.kind() else { return Err(invalid()) };
    if !path.is_absolute() || path.components().skip(2).any(|part| !matches!(part, Component::Normal(_))) {
        return Err(invalid());
    }
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6) {
        return Err(invalid());
    }
    for dir in path.ancestors().skip(1) {
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() || local::is_symlink_or_reparse(&meta) {
            return Err(invalid());
        }
    }
    let file = std::fs::OpenOptions::new()
        .read(true).custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    // Check the actual opened handle, not a second pathname lookup.
    let handle = file.as_raw_handle();
    let needed = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
    if needed == 0 || needed > 32768 {
        return Err(invalid());
    }
    let mut actual = vec![0_u16; needed as usize + 1];
    let n = unsafe { GetFinalPathNameByHandleW(handle, actual.as_mut_ptr(), actual.len() as u32, 0) };
    if n == 0 || n as usize >= actual.len() {
        return Err(invalid());
    }
    let expected: Vec<u16> = r"\\?\".encode_utf16().chain(path.as_os_str().encode_wide()).collect();
    if !String::from_utf16_lossy(&actual[..n as usize])
        .eq_ignore_ascii_case(&String::from_utf16_lossy(&expected))
    {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn secure_open(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    for part in path.ancestors() {
        if local::is_symlink_or_reparse(&part.symlink_metadata()?) {
            return Err(invalid());
        }
    }
    File::open(path)
}

fn token(entry: &Registered) -> String {
    // The random per-process hash keys keep URI tokens independent of
    // raw paths and prevent simple guesses of sequential registration IDs.
    format!("{PREFIX}{:016x}{:016x}.{}", TOKEN_A.hash_one(entry), TOKEN_B.hash_one(entry), entry.ext)
}

/// Only the Aurora config custom-art producer can register a known slot.
/// Never accept a string URL, dynamic filename, directory, or a remote path.
pub(crate) fn uri(root: &Path, app: model::AppId, kind: &str, ext: &str) -> Option<String> {
    let kind = approved_kind(kind)?;
    let ext = approved_ext(ext)?;
    if app == 0 || !root.is_absolute() || root.file_name()?.to_str()? != "custom-art" {
        return None;
    }
    let path = root.join(app.to_string()).join(format!("{kind}.{ext}"));
    let mut file = secure_open(&path).ok()?;
    let stamp = fingerprint(&file).ok()?;
    let mut header = [0; 12];
    file.read_exact(&mut header).ok()?;
    if !matches_magic(ext, &header) {
        return None;
    }
    let entry = Registered { path, app, kind, ext, stamp };
    let uri = token(&entry);
    let mut known = KNOWN.lock().ok()?;
    known.order.retain(|key| key != &uri);
    known.order.push_back(uri.clone());
    known.entries.insert(uri.clone(), entry);
    while known.entries.len() > MAX_ENTRIES {
        let key = known.order.pop_front()?;
        known.entries.remove(&key);
    }
    Some(uri)
}

pub(crate) fn revoke(app: model::AppId, kind: &str) {
    if let Ok(mut known) = KNOWN.lock() {
        let keys: Vec<_> = known.entries.iter()
            .filter(|(_, e)| e.app == app && e.kind == kind)
            .map(|(key, _)| key.clone()).collect();
        for key in keys {
            known.entries.remove(&key);
            known.order.retain(|existing| existing != &key);
        }
    }
}

pub(crate) fn install(ctx: &egui::Context) {
    let loader = LocalArt;
    if !ctx.is_loader_installed(loader.id()) {
        ctx.add_bytes_loader(Arc::new(loader));
    }
}

struct LocalArt;

impl BytesLoader for LocalArt {
    fn id(&self) -> &str { egui::generate_loader_id!(LocalArt) }

    fn load(&self, _: &egui::Context, uri: &str) -> BytesLoadResult {
        if !uri.starts_with(PREFIX) {
            return Err(LoadError::NotSupported);
        }
        let unavailable = || LoadError::Loading("HTTP 404 local artwork unavailable".into());
        let entry = KNOWN.lock().ok()
            .and_then(|known| known.entries.get(uri).cloned())
            .ok_or_else(unavailable)?;
        let file = secure_open(&entry.path).map_err(|_| unavailable())?;
        let before = fingerprint(&file).map_err(|_| unavailable())?;
        if before != entry.stamp {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| unavailable())?;
        let after = fingerprint(&file).map_err(|_| unavailable())?;
        if before != after || bytes.len() as u64 != before.len || !matches_magic(entry.ext, &bytes) {
            return Err(unavailable());
        }
        let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format().map_err(|_| unavailable())?
            .into_dimensions().map_err(|_| unavailable())?;
        if dims.0 == 0 || dims.1 == 0 || dims.0 > 8192 || dims.1 > 8192
            || u64::from(dims.0) * u64::from(dims.1) > MAX_PIXELS
        {
            return Err(unavailable());
        }
        // A Change/Reset could revoke the slot while the image was read.
        if !KNOWN.lock().ok().is_some_and(|known| known.entries.get(uri) == Some(&entry)) {
            return Err(unavailable());
        }
        let mime = match entry.ext { "png" => "image/png", "webp" => "image/webp", _ => "image/jpeg" };
        Ok(BytesPoll::Ready { size: None, bytes: Bytes::from(bytes), mime: Some(mime.to_owned()) })
    }

    // The registry stores metadata only. Egui owns and trims decoded images.
    fn forget(&self, _: &str) {}
    fn forget_all(&self) {}
    fn byte_size(&self) -> usize { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 2).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn w10_local_art_only_exact_registered_slots_and_revoke() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let app = 896_101;
        let path = root.join(app.to_string());
        std::fs::create_dir_all(&path).unwrap();
        let bytes = png();
        std::fs::write(path.join("capsule.png"), &bytes).unwrap();
        std::fs::write(path.join("hero.png"), &bytes).unwrap();
        let ctx = egui::Context::default();
        install(&ctx);
        let registered = uri(&root, app, "capsule", "png").unwrap();
        assert!(registered.starts_with(PREFIX));
        assert_eq!(uri(&root, app, "capsule", "png"), Some(registered.clone()));
        assert!(!registered.contains("capsule"));
        assert!(matches!(ctx.try_load_bytes(&registered), Ok(BytesPoll::Ready { bytes: body, .. }) if body.as_ref() == bytes.as_slice()));
        for raw in ["file:///tmp/capsule.png", "file://attacker/share/a.png", "file:///aurora-local-art/guess.png",
            "https://invalid.example/secret.png"] {
            assert!(ctx.try_load_bytes(raw).is_err());
        }
        assert!(uri(&root, app, "../capsule", "png").is_none());
        assert!(uri(&root, app, "hero", "../png").is_none());
        assert!(uri(&temp.path(), app, "hero", "png").is_none());
        assert!(uri(&root, 0, "capsule", "png").is_none());
        assert!(uri(&root, app, "hero", "jpg").is_none());
        revoke(app, "capsule");
        assert!(ctx.try_load_bytes(&registered).is_err());
    }

    #[test]
    fn w10_local_art_rejects_wrong_magic_oversize_and_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let app = 896_102;
        let path = root.join(app.to_string());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("hero.png"), b"not a registered image").unwrap();
        assert!(uri(&root, app, "hero", "png").is_none());
        let huge = File::create(path.join("logo.png")).unwrap();
        huge.set_len(MAX_BYTES + 1).unwrap();
        assert!(uri(&root, app, "logo", "png").is_none());
        drop(huge);
        std::fs::write(path.join("capsule.png"), png()).unwrap();
        let registered = uri(&root, app, "capsule", "png").unwrap();
        std::fs::write(path.join("capsule.png"), b"replacement").unwrap();
        let ctx = egui::Context::default();
        install(&ctx);
        assert!(ctx.try_load_bytes(&registered).is_err());
        revoke(app, "capsule");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w10_local_art_rejects_links_and_path_component_escape() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("capsule.png"), png()).unwrap();
        symlink(&outside, root.join("896103")).unwrap();
        assert!(uri(&root, 896103, "capsule", "png").is_none());
        let slot = root.join("896104");
        std::fs::create_dir(&slot).unwrap();
        symlink(outside.join("capsule.png"), slot.join("capsule.png")).unwrap();
        assert!(uri(&root, 896104, "capsule", "png").is_none());
        std::fs::hard_link(outside.join("capsule.png"), slot.join("hero.png")).unwrap();
        assert!(uri(&root, 896104, "hero", "png").is_none());
    }
}
