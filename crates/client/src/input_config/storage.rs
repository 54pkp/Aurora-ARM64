use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vdf::controller::MAX_BYTES;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

// Directory descendants and basenames are opaque single components, never
// another path. Validate them before any create/open/compare operation.
fn component(name: &str) -> io::Result<()> {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        || parts.next().is_some()
        || name.contains(['/', '\\', ':', '\0'])
        || name.ends_with(['.', ' '])
    {
        return Err(invalid("invalid controller layout path component"));
    }
    Ok(())
}

// Compare descriptors, not a cached path/mtime. Unix ctime also catches
// in-place edits that restore the file's original mtime.
fn same_snapshot(before: &Metadata, after: &Metadata) -> bool {
    if !after.is_file() || is_link(after) || before.len() != after.len() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        before.last_write_time() == after.last_write_time()
            && before.creation_time() == after.creation_time()
    }
    #[cfg(not(any(unix, windows)))]
    {
        matches!((before.modified(), after.modified()), (Ok(a), Ok(b)) if a == b)
    }
}

fn bounded(file: &File) -> io::Result<String> {
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) || meta.len() > MAX_BYTES as u64 {
        return Err(invalid("expected a regular controller layout of at most 4 MiB"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(invalid("controller layout exceeds 4 MiB"));
    }
    if bytes.len() as u64 != meta.len() || !same_snapshot(&meta, &file.metadata()?) {
        return Err(invalid("controller layout changed while being read"));
    }
    String::from_utf8(bytes).map_err(|_| invalid("controller layout is not UTF-8"))
}

pub(super) fn read_file(path: &Path) -> io::Result<String> {
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A read must not race an in-place writer or path replacement.
        open.custom_flags(0x00200000).share_mode(1); // FILE_FLAG_OPEN_REPARSE_POINT | FILE_SHARE_READ
    }
    bounded(&open.open(path)?)
}

/// Hold a directory handle throughout the read or commit. The roots are the
/// user's configured Steam/data directories. All descendants are untrusted.
pub(super) struct Directory {
    pub path: PathBuf,
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    #[cfg(windows)]
    _locks: Vec<File>,
}

impl Directory {
    pub fn open(root: &Path, parts: &[&str], create: bool) -> io::Result<Self> {
        for part in parts {
            component(part)?;
        }
        if create {
            fs::create_dir_all(root)?;
        }
        let mut path = root.canonicalize()?;
        #[cfg(unix)]
        use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
        #[cfg(unix)]
        let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        #[cfg(unix)]
        let mut fd = open(&path, flags, Mode::empty())?;
        #[cfg(windows)]
        let mut locks = vec![lock_directory(&path)?];
        for part in parts {
            path.push(part);
            #[cfg(unix)]
            {
                if create {
                    match mkdirat(&fd, *part, Mode::from_bits_truncate(0o700)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                fd = openat(&fd, *part, flags, Mode::empty())?;
            }
            #[cfg(not(unix))]
            {
                if create {
                    match fs::create_dir(&path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                }
                #[cfg(windows)]
                locks.push(lock_directory(&path)?);
            }
        }
        Ok(Self {
            path,
            #[cfg(unix)]
            fd,
            #[cfg(windows)]
            _locks: locks,
        })
    }

    #[cfg(unix)]
    fn open_read(&self, name: &str) -> io::Result<File> {
        component(name)?;
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        Ok(File::from(openat(&self.fd, name, flags, Mode::empty())?))
    }

    pub fn read(&self, name: &str) -> io::Result<String> {
        component(name)?;
        #[cfg(unix)]
        {
            bounded(&self.open_read(name)?)
        }
        #[cfg(not(unix))]
        read_file(&self.path.join(name))
    }

    pub fn commit(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        self.commit_inner(name, bytes, None, false, || true)
    }

    /// Publish a new immutable snapshot only if the destination was absent.
    /// The staged file is complete before a no-replace link exposes it.
    pub fn commit_new(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        self.commit_inner(name, bytes, None, true, || true)
    }

    // Verify the staged bytes and the exact original before the one publish
    // operation. No fallible post-write verification can misreport a changed
    // file as an unsuccessful edit.
    pub fn replace_checked(&self, name: &str, original: &str, bytes: &[u8]) -> io::Result<()> {
        self.replace_checked_guarded(name, original, bytes, || true)
    }

    /// The final admission callback runs after staging/fsync and the exact
    /// original-byte/identity check, immediately before publication. It must
    /// never wait for the UI, acquire an Input lease across I/O, or call I/O.
    pub(super) fn replace_checked_guarded(
        &self, name: &str, original: &str, bytes: &[u8], current: impl FnOnce() -> bool,
    ) -> io::Result<()> {
        // Serialize cooperating clients across processes, not only UI threads.
        // The claim disappears automatically; do not leave a stale lock on crash.
        let claim = self.replacement_claim(name)?;
        self.commit_inner(name, bytes, Some((original, &claim)), false, current)
    }

    fn replacement_claim(&self, name: &str) -> io::Result<File> {
        component(name)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use rustix::fs::{Mode,OFlags,openat};
            let f = File::from(openat(&self.fd,name,OFlags::RDWR|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty())?);
            if !f.metadata()?.is_file() { return Err(invalid("unsafe controller layout destination")); }
            // A separate open file description per writer, released by closing.
            if unsafe { libc::flock(f.as_raw_fd(),libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(f)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Do not hold the destination file open across replacement on Windows.
            // An exclusive CREATE_NEW sibling under our pinned directory is
            // removed by the OS when the handle closes, including on process exit.
            OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
                .custom_flags(0x04000000 | 0x00200000) // DELETE_ON_CLOSE | OPEN_REPARSE_POINT
                .open(self.path.join(format!(".{name}.edit-lock")))
        }
        #[cfg(not(any(unix,windows)))]
        { Err(io::Error::new(io::ErrorKind::Unsupported,"atomic custom layout edits unavailable")) }
    }

    fn check_replace(&self, name: &str, original: &str, claim: &File, bytes: &[u8], staged: String) -> io::Result<()> {
        if staged.as_bytes() != bytes {
            return Err(invalid("staged layout differs before publish"));
        }
        #[cfg(unix)]
        {
            // If the basename now refers to another inode, an advisory claim
            // on the previous inode says nothing about its replacement.
            let current = self.open_read(name)?;
            let observed = current.metadata()?;
            if !same_snapshot(&claim.metadata()?, &observed)
                || bounded(&current)? != original
                || !same_snapshot(&observed, &claim.metadata()?)
            {
                return Err(invalid("original controller layout changed before publish"));
            }
            // Reopen the basename immediately before publication as a final
            // identity check. This is not an atomic compare-and-swap against
            // processes that ignore the cooperative claim.
            if !same_snapshot(&observed, &self.open_read(name)?.metadata()?) {
                return Err(invalid("controller layout destination was replaced"));
            }
        }
        #[cfg(not(unix))]
        {
            let _ = claim; // Windows uses an exclusive sibling edit lock.
            if self.read(name)? != original {
                return Err(invalid("original controller layout changed before publish"));
            }
        }
        Ok(())
    }

    fn commit_inner(&self, name: &str, bytes: &[u8], expected: Option<(&str, &File)>, create_only: bool,
        current: impl FnOnce() -> bool) -> io::Result<()> {
        component(name)?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid("controller layout exceeds 4 MiB"));
        }
        let temp = format!(".{}.tmp", crate::ipc::os_random_hex(16));
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, Mode, OFlags, linkat, openat, renameat, statat, unlinkat};
            let mut f = File::from(openat(
                &self.fd, temp.as_str(), OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )?);
            let result = (|| {
                f.write_all(bytes)?;
                f.sync_all()?;
                match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(meta) if rustix::fs::FileType::from_raw_mode(meta.st_mode) == rustix::fs::FileType::RegularFile => {}
                    Err(rustix::io::Errno::NOENT) => {}
                    _ => return Err(invalid("unsafe controller layout destination")),
                }
                if let Some((original, claim)) = expected {
                    self.check_replace(name,original,claim,bytes,self.read(&temp)?)?;
                }
                if create_only {
                    if self.read(&temp)?.as_bytes() != bytes {
                        return Err(invalid("staged layout differs"));
                    }
                    // A same-directory hard link is atomic and cannot replace
                    // a destination even if it appeared after statat.
                    linkat(&self.fd, temp.as_str(), &self.fd, name, AtFlags::empty())?;
                    let _ = unlinkat(&self.fd, temp.as_str(), AtFlags::empty());
                } else {
                    if !current() { return Err(invalid("controller layout publication retired")); }
                    renameat(&self.fd, temp.as_str(), &self.fd, name)?;
                }
                Ok(())
            })();
            if result.is_err() {
                let _ = unlinkat(&self.fd, temp.as_str(), AtFlags::empty());
            }
            result
        }
        #[cfg(not(unix))]
        {
            let temp = self.path.join(temp);
            let mut f = OpenOptions::new().write(true).create_new(true).open(&temp)?;
            let destination = self.path.join(name);
            let result = (|| {
                f.write_all(bytes)?;
                f.sync_all()?;
                drop(f);
                match fs::symlink_metadata(&destination) {
                    Ok(meta) if !is_link(&meta) && meta.is_file() => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    _ => return Err(invalid("unsafe controller layout destination")),
                }
                if let Some((original, claim)) = expected {
                    self.check_replace(name,original,claim,bytes,read_file(&temp)?)?;
                }
                if create_only {
                    if read_file(&temp)?.as_bytes() != bytes {
                        return Err(invalid("staged layout differs"));
                    }
                    fs::hard_link(&temp, &destination)?;
                    let _ = fs::remove_file(&temp);
                    Ok(())
                } else {
                    if !current() { return Err(invalid("controller layout publication retired")); }
                    fs::rename(&temp, destination)
                }
            })();
            if result.is_err() {
                let _ = fs::remove_file(temp);
            }
            result
        }
    }
}

#[cfg(windows)]
fn lock_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = OpenOptions::new().access_mode(0x80).share_mode(3)
        .custom_flags(0x02000000 | 0x00200000).open(path)?; // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
    let meta = dir.metadata()?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(invalid("unsafe controller layout directory"));
    }
    Ok(dir)
}

#[cfg(all(test,any(unix,windows)))]
mod w42_storage_tests {
    use super::*;
    #[test]
    fn w52_storage_component_rejects_scope_escape() {
        for bad in ["", ".", "..", "../game2", "game1/../game2", "game2\\file.vdf",
            "/game2", "C:other", "layout.vdf:alias", "layout.vdf.", "layout.vdf ", "bad\0name"] {
            assert!(component(bad).is_err(), "{bad:?}");
        }
        for good in ["controller-bindings", "655", "42", "community", "same-id.vdf", "模板.vdf"] {
            assert!(component(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn w52_storage_same_template_name_isolated_and_bad_bytes_never_fallback() {
        let root = tempfile::tempdir().unwrap();
        let a = Directory::open(root.path(), &["controller-bindings", "655", "42", "community"], true).unwrap();
        let b = Directory::open(root.path(), &["controller-bindings", "655", "43", "community"], true).unwrap();
        a.commit_new("7.vdf", b"game A").unwrap();
        assert!(b.read("7.vdf").is_err());
        b.commit_new("7.vdf", b"game B").unwrap();
        assert!(b.replace_checked("7.vdf", "game A", b"wrong").is_err());
        assert_eq!(b.read("7.vdf").unwrap(), "game B");
        assert_eq!(a.read("7.vdf").unwrap(), "game A");
        assert!(b.read("../42/community/7.vdf").is_err());
        assert!(b.commit_new("../7.vdf", b"bad").is_err());
        // A corrupt stored byte sequence is an error, never an absent
        // layout or a usable cached one from the preceding game.
        fs::write(b.path.join("bad.vdf"), [0xff, 0xfe]).unwrap();
        let err = b.read("bad.vdf").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(b.replace_checked("bad.vdf", "", b"new").is_err());
        assert_eq!(fs::read(b.path.join("bad.vdf")).unwrap(), [0xff, 0xfe]);
    }

    #[cfg(unix)]
    #[test]
    fn w52_storage_symlink_descendant_and_same_bytes_replacement_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let a = Directory::open(root.path(), &["one"], true).unwrap();
        a.commit_new("same.vdf", b"original").unwrap();
        symlink(&a.path, root.path().join("other")).unwrap();
        assert!(Directory::open(root.path(), &["other"], false).is_err());
        assert!(Directory::open(root.path(), &["other"], true).is_err());
        symlink(a.path.join("same.vdf"), a.path.join("alias.vdf")).unwrap();
        assert!(a.read("alias.vdf").is_err());
        let claim = a.replacement_claim("same.vdf").unwrap();
        fs::rename(a.path.join("same.vdf"), a.path.join("old.vdf")).unwrap();
        a.commit_new("same.vdf", b"original").unwrap();
        assert!(a.check_replace("same.vdf", "original", &claim, b"new", "new".into()).is_err());
        assert_eq!(a.read("same.vdf").unwrap(), "original");
        assert_eq!(a.read("old.vdf").unwrap(), "original");
    }

    #[test]
    fn w52_private_final_publish_lease_rejects_staged_bytes_without_replacement() {
        use std::cell::Cell;
        let root=tempfile::tempdir().unwrap();
        let dir=Directory::open(root.path(),&["synthetic"],true).unwrap();
        dir.commit_new("layout.vdf",b"before").unwrap();
        let checks=Cell::new(0);
        assert!(dir.replace_checked_guarded("layout.vdf","before",b"rejected",||{
            checks.set(checks.get()+1);false
        }).is_err());
        assert_eq!(checks.get(),1);
        assert_eq!(dir.read("layout.vdf").unwrap(),"before");
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(),1);
        dir.replace_checked_guarded("layout.vdf","before",b"after",||{
            checks.set(checks.get()+1);true
        }).unwrap();
        assert_eq!(checks.get(),2);
        assert_eq!(dir.read("layout.vdf").unwrap(),"after");
        assert!(dir.replace_checked_guarded("layout.vdf","before",b"stale",||{
            panic!("changed original must never reach final lease admission")
        }).is_err());
        assert_eq!(dir.read("layout.vdf").unwrap(),"after");
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(),1);
    }

    #[test]
    fn w52_private_create_only_does_not_replace_a_newer_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let dir = Directory::open(root.path(), &["synthetic"], true).unwrap();
        dir.commit_new("layout.vdf", b"first").unwrap();
        assert!(dir.commit_new("layout.vdf", b"late create").is_err());
        assert_eq!(dir.read("layout.vdf").unwrap(), "first");
        dir.replace_checked("layout.vdf", "first", b"current").unwrap();
        assert!(dir.replace_checked("layout.vdf", "first", b"late replace").is_err());
        assert_eq!(dir.read("layout.vdf").unwrap(), "current");
    }

    #[test]
    fn w53_old_named_layout_cancel_and_retry_preserve_other_bindings() {
        use vdf::controller::LayoutDocument;

        let root = tempfile::tempdir().unwrap();
        // Same display title, but different controller metadata, different
        // immutable private layout IDs, and a second game with the same file ID.
        let previous = concat!(
            "\u{feff}\"controller_mappings\" {\r\n",
            " \"title\" \"Shared layout\" \"controller_type\" \"controller_xboxone\"\r\n",
            " \"preset\" { \"id\" \"0\" \"name\" \"Default\" }\r\n",
            " \"future_metadata\" \"keep me\"\r\n",
            "}\r\n",
        );
        let peer = r#""controller_mappings" {
            "title" "Shared layout" "controller_type" "controller_ps4"
            "preset" { "id" "0" "name" "Default" }
        }"#;
        let other_game = r#""controller_mappings" {
            "title" "Shared layout" "controller_type" "controller_switch_pro"
            "preset" { "id" "0" "name" "Default" }
        }"#;
        let id_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.vdf";
        let id_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.vdf";
        let game_a = ["controller-bindings", "655", "42", "custom"];
        let game_b = ["controller-bindings", "655", "43", "custom"];
        {
            let dir = Directory::open(root.path(), &game_a, true).unwrap();
            dir.commit_new(id_a, previous.as_bytes()).unwrap();
            dir.commit_new(id_b, peer.as_bytes()).unwrap();
            let dir = Directory::open(root.path(), &game_b, true).unwrap();
            dir.commit_new(id_a, other_game.as_bytes()).unwrap();
        }
        let dir = Directory::open(root.path(), &game_a, false).unwrap();
        let original = dir.read(id_a).unwrap();
        assert_eq!(original, previous);
        let original_doc = LayoutDocument::parse(&original).unwrap();
        let peer_doc = LayoutDocument::parse(&dir.read(id_b).unwrap()).unwrap();
        assert_eq!(original_doc.title(), peer_doc.title());
        assert_eq!(peer_doc.title(), Some("Shared layout"));
        assert_ne!(
            original_doc.mappings().str("controller_type"),
            peer_doc.mappings().str("controller_type"),
        );
        let mut edited = original_doc.clone();
        edited.set_title("Shared layout (edited)");
        let staged = edited.write();
        assert_eq!(
            dir.replace_checked_guarded(id_a, &original, staged.as_bytes(), || false)
                .unwrap_err().to_string(),
            "controller layout publication retired",
        );
        assert_eq!(dir.read(id_a).unwrap(), previous);
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 2);

        dir.replace_checked_guarded(id_a, &original, staged.as_bytes(), || true).unwrap();
        drop(dir);
        let dir = Directory::open(root.path(), &game_a, false).unwrap();
        let reloaded = LayoutDocument::parse(&dir.read(id_a).unwrap()).unwrap();
        assert_eq!(reloaded, edited);
        assert_eq!(reloaded.mappings().str("future_metadata"), Some("keep me"));
        assert!(dir.replace_checked(id_a, &original, staged.as_bytes()).is_err());
        assert_eq!(dir.read(id_a).unwrap(), staged);
        assert_eq!(dir.read(id_b).unwrap(), peer);
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 2);
        let dir = Directory::open(root.path(), &game_b, false).unwrap();
        assert_eq!(dir.read(id_a).unwrap(), other_game);
    }

    #[cfg(windows)]
    #[test]
    fn w55o_native_publish_failure_keeps_same_caption_device_slots_retryable() {
        use std::os::windows::fs::OpenOptionsExt;
        use vdf::controller::LayoutDocument;

        let root = tempfile::tempdir().unwrap();
        let slots = Directory::open(
            root.path(),
            &["controller-bindings", "655", "42", "custom"],
            true,
        )
        .unwrap();
        let xbox_id = "44444444444444444444444444444444.vdf";
        let ps_id = "55555555555555555555555555555555.vdf";
        let xbox = "\"controller_mappings\" { \"title\" \"Same caption\" \"controller_type\" \"controller_xboxone\" \"future_metadata\" \"X\" }\r\n";
        let ps = "\"controller_mappings\" { \"title\" \"Same caption\" \"controller_type\" \"controller_ps4\" \"future_metadata\" \"P\" }\r\n";
        slots.commit_new(xbox_id, xbox.as_bytes()).unwrap();
        slots.commit_new(ps_id, ps.as_bytes()).unwrap();
        let xbox_preview = LayoutDocument::parse(&slots.read(xbox_id).unwrap()).unwrap();
        let ps_preview = LayoutDocument::parse(&slots.read(ps_id).unwrap()).unwrap();
        assert_eq!(xbox_preview.title(), ps_preview.title());

        // A live reader on Windows denies DELETE, so the real publish (not
        // the earlier admission guard or byte comparison) must fail.
        let reader = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(slots.path.join(xbox_id))
            .unwrap();
        let mut draft = xbox_preview.clone();
        draft.set_title("Renamed Xbox");
        let entered_publish = std::cell::Cell::new(false);
        let failure = slots
            .replace_checked_guarded(xbox_id, xbox, draft.write().as_bytes(), || {
                entered_publish.set(true);
                true
            })
            .unwrap_err();
        assert!(entered_publish.get(), "{failure}");
        assert!(failure.raw_os_error().is_some(), "{failure}");
        assert_eq!(slots.read(xbox_id).unwrap(), xbox);
        assert_eq!(slots.read(ps_id).unwrap(), ps);
        assert_eq!(fs::read_dir(&slots.path).unwrap().count(), 2);

        // Switching the selected source reuses neither the old ID nor its
        // draft. The second device is still writable while the first is held.
        let mut next = ps_preview;
        next.set_title("Renamed PlayStation");
        let encoded = next.write();
        slots
            .replace_checked(ps_id, ps, encoded.as_bytes())
            .unwrap();
        drop(reader);
        drop(slots);
        let slots = Directory::open(
            root.path(),
            &["controller-bindings", "655", "42", "custom"],
            false,
        )
        .unwrap();
        let persisted = LayoutDocument::parse(&slots.read(ps_id).unwrap()).unwrap();
        assert_eq!(persisted, next);
        assert_eq!(persisted.mappings().str("future_metadata"), Some("P"));
        assert_eq!(
            persisted.mappings().str("controller_type"),
            Some("controller_ps4")
        );
        assert_eq!(slots.read(xbox_id).unwrap(), xbox);
        assert_eq!(fs::read_dir(&slots.path).unwrap().count(), 2);
    }

    #[test]
    fn w55o_empty_snapshot_is_not_absent_or_a_valid_unbound_preview() {
        use vdf::controller::LayoutDocument;

        let root = tempfile::tempdir().unwrap();
        let slots = Directory::open(root.path(), &["custom"], true).unwrap();
        let occupied = "66666666666666666666666666666666.vdf";
        let fresh = "77777777777777777777777777777777.vdf";
        slots.commit_new(occupied, b"").unwrap();
        let empty = slots.read(occupied).unwrap();
        assert!(empty.is_empty());
        assert!(LayoutDocument::parse(&empty).is_err());
        let mut unbound = LayoutDocument::automatic();
        unbound.set_title("Intentional unbound layout");
        let raw = unbound.write();
        assert!(slots.commit_new(occupied, raw.as_bytes()).is_err());
        assert_eq!(slots.read(occupied).unwrap(), "");
        slots.commit_new(fresh, raw.as_bytes()).unwrap();
        let saved = LayoutDocument::parse(&slots.read(fresh).unwrap()).unwrap();
        assert_eq!(saved, unbound);
        assert_eq!(saved.title(), Some("Intentional unbound layout"));
        assert_eq!(saved.overrides().count(), 0);
        assert_eq!(fs::read_dir(&slots.path).unwrap().count(), 2);
    }

    #[test]
    fn w42_contended_private_replace_fails_without_modifying_original() {
        let root = std::env::temp_dir().join(format!("w42-private-store-{}",crate::ipc::os_random_hex(16)));
        let dir = Directory::open(&root,&["custom"],true).unwrap();
        dir.commit("fixture.vdf",b"old").unwrap();
        let claim = dir.replacement_claim("fixture.vdf").unwrap();
        assert!(dir.replace_checked("fixture.vdf","old",b"late").is_err());
        assert_eq!(dir.read("fixture.vdf").unwrap(),"old");
        drop(claim);
        dir.replace_checked("fixture.vdf","old",b"new").unwrap();
        assert_eq!(dir.read("fixture.vdf").unwrap(),"new");
        assert_eq!(std::fs::read_dir(&dir.path).unwrap().count(),1);
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }
}
