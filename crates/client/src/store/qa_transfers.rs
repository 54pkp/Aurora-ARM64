//! Dedicated per-process queue directory. Never substitute a HOME, a config
//! directory or a root for other offline data. No path fallback on an I/O error.
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(super) struct Scope(File);

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(denied()) }
}

fn fd(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn owned(meta: &Metadata, mode: u32) -> io::Result<()> {
    // SAFETY: geteuid takes no arguments and has no error return.
    let uid = unsafe { libc::geteuid() };
    require(meta.uid() == uid && meta.mode() & 0o7777 == mode)
}

fn child(parent: &File, name: &str) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(fd(parent).join(name))?;
    owned(&f.metadata()?, 0o700)?;
    Ok(f)
}

fn regular(m: &Metadata) -> io::Result<()> {
    require(m.is_file() && m.nlink() == 1)?;
    owned(m, 0o600)
}

fn component(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn contents(dir: &File, only: Option<&str>) -> io::Result<()> {
    let mut entries = fs::read_dir(fd(dir))?;
    if let Some(name) = only {
        require(
            entries
                .next()
                .transpose()?
                .is_some_and(|e| e.file_name() == OsStr::new(name)),
        )?;
    }
    require(entries.next().is_none())
}

impl Scope {
    pub(super) fn open(seed: &File, ron: &OsStr, dir: &OsStr, steam: &OsStr) -> io::Result<Self> {
        // Derive all three paths from one QA session. Match the literal bytes
        // so repeated separators, ".." and a trailing slash are not accepted.
        let root = steam
            .to_str()
            .and_then(|v| v.strip_prefix("/tmp/agy-qa-"))
            .and_then(|v| v.strip_suffix("/Steam"))
            .ok_or_else(denied)?;
        let (group, session) = root.split_once('/').ok_or_else(denied)?;
        require(component(group) && component(session))?;
        let group = format!("agy-qa-{group}");
        let key = format!("{group}-{session}");
        require(
            ron == OsStr::new(&format!("/tmp/{key}/qa-app.ron"))
                && dir == OsStr::new(&format!("/tmp/{key}/transfers")),
        )?;
        let tmp = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open("/tmp")?;
        let tm = tmp.metadata()?;
        require(tm.uid() == 0 && tm.mode() & 0o1000 != 0)?;
        let seed_dir = child(&tmp, &key)?;
        let expected = fs::symlink_metadata(fd(&seed_dir).join("qa-app.ron"))?;
        let pinned = seed.metadata()?;
        regular(&expected)?;
        require(
            pinned.len() > 0 && (pinned.dev(), pinned.ino()) == (expected.dev(), expected.ino()),
        )?;
        let transfers = child(&seed_dir, "transfers")?;
        fs4::FileExt::try_lock(&transfers).map_err(|_| denied())?;
        contents(&transfers, None)?;

        let session_dir = child(&child(&tmp, &group)?, session)?;
        let steam_dir = child(&session_dir, "Steam")?;
        let apps = child(&steam_dir, "steamapps")?;
        let common = child(&apps, "common")?;
        contents(&steam_dir, Some("steamapps"))?;
        contents(&apps, Some("common"))?;
        contents(&common, None)?;
        Ok(Self(transfers))
    }

    pub(super) fn root(&self) -> PathBuf {
        fd(&self.0)
    }

    fn check_path(&self, path: &Path) -> io::Result<()> {
        require(path.parent() == Some(self.root().as_path()))?;
        owned(&self.0.metadata()?, 0o700)
    }

    pub(super) fn check_write(&self, path: &Path) -> io::Result<()> {
        self.check_path(path)?;
        match fs::symlink_metadata(path) {
            Ok(m) => regular(&m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub(super) fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.check_path(path)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)?;
        regular(&file.metadata()?)?;
        let mut data = Vec::new();
        File::open(fd(&file))?.read_to_end(&mut data)?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    fn fixture(test: impl FnOnce(&File, &Path, &Path, &Path)) {
        let group = tempfile::Builder::new()
            .prefix("agy-qa-")
            .tempdir_in("/tmp")
            .unwrap();
        let prefix = format!("{}-", group.path().file_name().unwrap().to_str().unwrap());
        let private = tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir_in("/tmp")
            .unwrap();
        for path in [group.path(), private.path()] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let name = private
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix(&prefix)
            .unwrap();
        let steam = group.path().join(name).join("Steam");
        let dir = private.path().join("transfers");
        let ron = private.path().join("qa-app.ron");
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).recursive(true);
        builder.create(steam.join("steamapps/common")).unwrap();
        builder.create(&dir).unwrap();
        fs::write(&ron, b"()").unwrap();
        fs::set_permissions(&ron, fs::Permissions::from_mode(0o600)).unwrap();
        test(&File::open(&ron).unwrap(), &ron, &dir, &steam);
    }

    #[test]
    fn requires_matched_seed_empty_private_library_and_exclusive_queue() {
        fixture(|file, ron, dir, steam| {
            let open = || Scope::open(file, ron.as_os_str(), dir.as_os_str(), steam.as_os_str());
            let scope = open().unwrap();
            assert!(open().is_err());
            assert!(scope.read(ron).is_err());
            assert!(scope.check_write(ron).is_err());
            drop(scope);
            assert!(
                Scope::open(
                    file,
                    ron.as_os_str(),
                    dir.as_os_str(),
                    OsStr::new("/tmp/Steam")
                )
                .is_err()
            );
            assert!(
                Scope::open(file, ron.as_os_str(), steam.as_os_str(), steam.as_os_str()).is_err()
            );
            let other = File::open(dir).unwrap();
            assert!(
                Scope::open(&other, ron.as_os_str(), dir.as_os_str(), steam.as_os_str()).is_err()
            );
            fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
            assert!(open().is_err());
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(steam.join("steamapps/libraryfolders.vdf"), b"fixture").unwrap();
            assert!(open().is_err());
        });
    }

    #[test]
    fn queue_rejects_aliases_and_keeps_its_original_directory() {
        fixture(|file, ron, dir, steam| {
            let open = || Scope::open(file, ron.as_os_str(), dir.as_os_str(), steam.as_os_str());
            let scope = open().unwrap();
            let moved = dir.with_file_name("moved");
            fs::rename(dir, &moved).unwrap();
            symlink(steam, dir).unwrap();
            for name in [
                "downloads-17.json",
                "cloud-pending-17.json",
                "cloud-pending-17-413150.hold",
            ] {
                let path = scope.root().join(name);
                scope.check_write(&path).unwrap();
                super::super::write_in_private_dir(&scope.root(), &path, b"fixture").unwrap();
                assert_eq!(scope.read(&path).unwrap(), b"fixture");
                assert!(!steam.join(name).exists());
            }
            for alias in ["symbolic", "hard"] {
                let path = scope.root().join(alias);
                if alias == "symbolic" {
                    symlink(ron, &path).unwrap();
                } else {
                    fs::hard_link(moved.join("downloads-17.json"), &path).unwrap();
                }
                assert!(scope.read(&path).is_err());
                assert!(scope.check_write(&path).is_err());
            }
            drop(scope);
            assert!(open().is_err());
            assert_eq!(fs::read(ron).unwrap(), b"()");
        });
        fixture(|file, ron, dir, steam| {
            fs::write(dir.join("stale"), b"fixture").unwrap();
            assert!(
                Scope::open(file, ron.as_os_str(), dir.as_os_str(), steam.as_os_str()).is_err()
            );
        });
    }
}
