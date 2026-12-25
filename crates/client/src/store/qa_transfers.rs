//! Dedicated per-process queue directory. Never substitute a HOME, a config
//! directory or a root for other offline data. No path fallback on an I/O error.
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Transfers,
    Cloud,
}

pub(super) struct Scope {
    directory: File,
    mode: Mode,
}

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
    pub(super) fn select(
        seed: &File,
        ron: &OsStr,
        transfers: Option<&OsStr>,
        cloud: Option<&OsStr>,
        steam: Option<&OsStr>,
    ) -> io::Result<Self> {
        match (transfers, cloud, steam) {
            (Some(dir), None, Some(steam)) => Self::open(seed, ron, dir, steam),
            (None, Some(dir), None) => {
                let id = ron
                    .to_str()
                    .and_then(|s| s.strip_prefix("/tmp/agy-qa-"))
                    .and_then(|s| s.strip_suffix("/qa-app.ron"))
                    .filter(|s| component(s))
                    .ok_or_else(denied)?;
                let key = format!("agy-qa-{id}");
                require(dir == OsStr::new(&format!("/tmp/{key}/cloud")))?;
                let tmp = Self::tmp()?;
                Self::lock(&tmp, seed, &key, Mode::Cloud)
            }
            // An empty environment value still counts as an override.
            _ => Err(denied()),
        }
    }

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
        let tmp = Self::tmp()?;
        let scope = Self::lock(&tmp, seed, &key, Mode::Transfers)?;
        let session_dir = child(&child(&tmp, &group)?, session)?;
        let steam_dir = child(&session_dir, "Steam")?;
        let apps = child(&steam_dir, "steamapps")?;
        let common = child(&apps, "common")?;
        contents(&steam_dir, Some("steamapps"))?;
        contents(&apps, Some("common"))?;
        contents(&common, None)?;
        Ok(scope)
    }

    fn tmp() -> io::Result<File> {
        let tmp = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open("/tmp")?;
        let tm = tmp.metadata()?;
        require(tm.uid() == 0 && tm.mode() & 0o1000 != 0)?;
        Ok(tmp)
    }

    fn lock(tmp: &File, seed: &File, key: &str, mode: Mode) -> io::Result<Self> {
        let seed_dir = child(tmp, key)?;
        let expected = fs::symlink_metadata(fd(&seed_dir).join("qa-app.ron"))?;
        let pinned = seed.metadata()?;
        regular(&expected)?;
        regular(&pinned)?;
        require(
            pinned.len() > 0 && (pinned.dev(), pinned.ino()) == (expected.dev(), expected.ino()),
        )?;
        let name = match mode {
            Mode::Transfers => "transfers",
            Mode::Cloud => "cloud",
        };
        let directory = child(&seed_dir, name)?;
        fs4::FileExt::try_lock(&directory).map_err(|_| denied())?;
        contents(&directory, None)?;
        Ok(Self { directory, mode })
    }

    pub(super) fn root(&self) -> PathBuf {
        fd(&self.directory)
    }

    pub(super) fn downloads(&self) -> Option<PathBuf> {
        (self.mode == Mode::Transfers).then(|| self.root())
    }

    fn check_path(&self, path: &Path) -> io::Result<()> {
        require(path.parent() == Some(self.root().as_path()))?;
        owned(&self.directory.metadata()?, 0o700)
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
    fn cloud_only_keeps_the_download_queue_and_rejects_even_empty_overrides() {
        fixture(|seed, ron, transfers, steam| {
            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            let c = Some(cloud.as_os_str());
            let t = Some(transfers.as_os_str());
            let s = Some(steam.as_os_str());
            let empty = Some(OsStr::new(""));
            let select = |t, c, s| Scope::select(seed, ron.as_os_str(), t, c, s);
            for (a, b, root) in [
                (None, None, None),
                (None, c, s),
                (None, c, empty),
                (empty, c, None),
                (t, c, None),
                (t, c, s),
                (t, None, None),
                (t, None, empty),
                (None, empty, None),
                (None, t, None),
                (c, None, s),
            ] {
                assert!(select(a, b, root).is_err());
            }
            let both = select(t, None, s).unwrap();
            assert_eq!(both.downloads(), Some(both.root()));
            drop(both);
            let scope = select(None, c, None).unwrap();
            assert_eq!(scope.downloads(), None);
            assert!(select(None, c, None).is_err());
            assert!(
                scope
                    .check_write(&transfers.join("downloads-17.json"))
                    .is_err()
            );
            let marker = scope.root().join("cloud-pending-17-1299360.hold");
            scope.check_write(&marker).unwrap();
            super::super::write_in_private_dir(&scope.root(), &marker, b"held").unwrap();
            assert_eq!(scope.read(&marker).unwrap(), b"held");
            assert_eq!(fs::read(ron).unwrap(), b"()");
            assert_eq!(fs::read_dir(transfers).unwrap().count(), 0);
            drop(scope);
            // A previous marker makes this session non-empty even after unlock.
            assert!(select(None, c, None).is_err());
        });
    }

    #[test]
    fn cloud_only_rejects_wrong_seed_alias_and_permission_changes() {
        fixture(|seed, ron, transfers, _| {
            let cloud = ron.with_file_name("cloud");
            let open = |f: &File, path: &Path| {
                Scope::select(f, ron.as_os_str(), None, Some(path.as_os_str()), None)
            };
            assert!(open(seed, &cloud).is_err());
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            assert!(open(seed, &transfers.join("../cloud")).is_err());
            assert!(open(seed, &cloud.join("")).is_err());
            let other = ron.with_file_name("other.ron");
            fs::write(&other, b"()").unwrap();
            fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(open(&File::open(other).unwrap(), &cloud).is_err());
            fs::set_permissions(&cloud, fs::Permissions::from_mode(0o750)).unwrap();
            assert!(open(seed, &cloud).is_err());
            fs::set_permissions(&cloud, fs::Permissions::from_mode(0o700)).unwrap();
            let scope = open(seed, &cloud).unwrap();
            let moved = ron.with_file_name("moved-cloud");
            fs::rename(&cloud, &moved).unwrap();
            symlink(transfers, &cloud).unwrap();
            assert!(open(seed, &cloud).is_err());
            let queue = scope.root().join("cloud-pending-17.json");
            scope.check_write(&queue).unwrap();
            super::super::write_in_private_dir(&scope.root(), &queue, b"[]").unwrap();
            assert_eq!(
                fs::read(moved.join("cloud-pending-17.json")).unwrap(),
                b"[]"
            );
            assert_eq!(fs::read_dir(transfers).unwrap().count(), 0);
            fs::set_permissions(&moved, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(scope.read(&queue).is_err());
            assert!(scope.check_write(&queue).is_err());
        });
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
