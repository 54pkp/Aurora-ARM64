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
    play: Option<Play>,
    // Both modes use the same qa-app.ron in this session directory. Hold
    // its advisory exclusive lock for the whole Scope, not just admission.
    // Last field: release it only after the mode directory and play pins.
    session: File,
}

const PLAY_DIRS: [&str; 12] = [
    "compatdata",
    "client-source",
    "client-shim",
    "client-data",
    "home",
    "config",
    "cache",
    "data",
    "state",
    "tmp",
    "shadercache",
    "installscript",
];

struct Play {
    app_id: u32,
    mount: u64,
    session_path: PathBuf,
    seed: File,
    root: File,
    children: Vec<File>,
    // Owned by the parent process, never the game's writable HOME. The
    // preferences die with these pins, before the session lock is released.
    runtime: std::sync::Mutex<crate::runtime_config::RuntimeFile>,
}

fn play_id(raw: &OsStr) -> io::Result<u32> {
    let text = raw.to_str().ok_or_else(denied)?;
    let id: u32 = text.parse().map_err(|_| denied())?;
    require(id != 0 && text == id.to_string())?;
    Ok(id)
}

fn mount_id(file: &File) -> io::Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let mut ids = info.lines().filter_map(|s| s.strip_prefix("mnt_id:"));
    let value = ids.next().ok_or_else(denied)?.trim();
    require(ids.next().is_none() && value.bytes().all(|b| b.is_ascii_digit()))?;
    let id = value.parse().map_err(|_| denied())?;
    require(id != 0)?;
    Ok(id)
}

// Compare the path a child would see with a live pin, including bind mounts.
// A queue FD path is only valid in Aurora; never export it as the game root.
fn verify_pin(file: &File, path: &Path, mount: u64) -> io::Result<()> {
    require(path.is_absolute() && fs::read_link(fd(file))? == path)?;
    let current = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    let a = file.metadata()?;
    let b = current.metadata()?;
    require(
        !b.is_symlink()
            && (a.dev(), a.ino()) == (b.dev(), b.ino())
            && mount_id(file)? == mount
            && mount_id(&current)? == mount,
    )
}

fn fresh_child(parent: &File, name: &str, mount: u64) -> io::Result<File> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(fd(parent).join(name))?;
    let dir = child(parent, name)?;
    require(mount_id(&dir)? == mount)?;
    contents(&dir, None)?;
    Ok(dir)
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
        // The mode-specific directory locks alone permit Cloud and Transfers
        // to concurrently write the same seeded application state. Acquire
        // their common, already validated 0700 session pin FIRST. Unlike a
        // file lock on qa-app.ron, this survives replacement of that file.
        // Non-blocking admission: every error below drops this owned FD.
        fs4::FileExt::try_lock(&seed_dir).map_err(|_| denied())?;
        let expected = fs::symlink_metadata(fd(&seed_dir).join("qa-app.ron"))?;
        let pinned = seed.metadata()?;
        regular(&expected)?;
        regular(&pinned)?;
        require(
            pinned.len() > 0 && (pinned.dev(), pinned.ino()) == (expected.dev(), expected.ino()),
        )?;
        let directory = child(&seed_dir, mode.name())?;
        fs4::FileExt::try_lock(&directory).map_err(|_| denied())?;
        contents(&directory, None)?;
        Ok(Self {
            directory,
            mode,
            play: None,
            session: seed_dir,
        })
    }

    fn verify_base(&self, seed: &File, path: &Path, mount: u64) -> io::Result<()> {
        let tmp = Self::tmp()?;
        require(mount_id(&tmp)? == mount && path.parent() == Some(Path::new("/tmp")))?;
        // Revalidate the actual lifetime lock pin. Do not reopen/re-lock
        // the session independently when enabling or checking private play.
        owned(&self.session.metadata()?, 0o700)?;
        verify_pin(&self.session, path, mount)?;
        regular(&seed.metadata()?)?;
        verify_pin(seed, &path.join("qa-app.ron"), mount)?;
        owned(&self.directory.metadata()?, 0o700)?;
        verify_pin(&self.directory, &path.join(self.mode.name()), mount)
    }

    pub(super) fn with_play(
        mut self,
        requested: Option<&OsStr>,
        seed: &File,
        ron: &Path,
    ) -> io::Result<Self> {
        let Some(raw) = requested else {
            return Ok(self);
        };
        let app_id = play_id(raw)?;
        let session_path = ron.parent().ok_or_else(denied)?.to_path_buf();
        require(session_path.file_name().and_then(OsStr::to_str)
            .is_some_and(|s| s.strip_prefix("agy-qa-").is_some_and(component)))?;
        let tmp = Self::tmp()?;
        let mount = mount_id(&tmp)?;
        self.verify_base(seed, &session_path, mount)?;
        require(seed.metadata()?.len() > 0)?;
        contents(&self.directory, None)?;
        let root = fresh_child(&self.directory, &format!("play-{app_id}"), mount)?;
        let children = PLAY_DIRS
            .iter()
            .map(|name| fresh_child(&root, name, mount))
            .collect::<io::Result<Vec<_>>>()?;
        let play = Play {
            app_id,
            mount,
            session_path,
            seed: seed.try_clone()?,
            root,
            children,
            runtime: Default::default(),
        };
        for dir in &play.children {
            contents(dir, None)?;
        }
        self.play = Some(play);
        self.play_root(app_id)?.ok_or_else(denied)?;
        Ok(self)
    }

    pub(super) fn play_active(&self) -> bool {
        self.play.is_some()
    }

    pub(super) fn play_root(&self, app_id: u32) -> io::Result<Option<PathBuf>> {
        let Some(play) = &self.play else {
            return Ok(None);
        };
        require(app_id == play.app_id)?;
        self.verify_base(&play.seed, &play.session_path, play.mount)?;
        let path = play
            .session_path
            .join(self.mode.name())
            .join(format!("play-{app_id}"));
        owned(&play.root.metadata()?, 0o700)?;
        verify_pin(&play.root, &path, play.mount)?;
        for (name, file) in PLAY_DIRS.iter().zip(&play.children) {
            owned(&file.metadata()?, 0o700)?;
            verify_pin(file, &path.join(name), play.mount)?;
        }
        // The game may write below its pre-created directories. Extra
        // top-level entries, including file aliases, are never expected.
        for entry in fs::read_dir(fd(&play.root))? {
            let name = entry?.file_name();
            require(name.to_str().is_some_and(|s| PLAY_DIRS.contains(&s)))?;
        }
        Ok(Some(path))
    }

    pub(super) fn play_runtime(
        &self,
        app_id: u32,
    ) -> io::Result<&std::sync::Mutex<crate::runtime_config::RuntimeFile>> {
        self.play_root(app_id)?.ok_or_else(denied)?;
        Ok(&self.play.as_ref().ok_or_else(denied)?.runtime)
    }

    pub(super) fn root(&self) -> PathBuf {
        fd(&self.directory)
    }

    // The dedicated Transfers directory is distinct from Cloud queue isolation.
    pub(super) fn downloads(&self) -> Option<PathBuf> {
        (self.mode == Mode::Transfers).then(|| self.root())
    }

    pub(super) fn download_queue_dir(&self) -> Option<PathBuf> {
        self.downloads().or_else(|| {
            (self.mode == Mode::Cloud && self.play_active()).then(|| self.root())
        })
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

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Transfers => "transfers",
            Self::Cloud => "cloud",
        }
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
    fn play_id_requires_a_canonical_nonzero_decimal_u32() {
        use std::os::unix::ffi::OsStrExt;
        let malformed = ["", "0", "-1", "+1", "01", " 1", "1 ", "1\n", "1/2", "1.0"];
        for raw in malformed.into_iter().chain(["4294967296"]) {
            assert!(play_id(OsStr::new(raw)).is_err());
        }
        assert!(play_id(OsStr::from_bytes(b"\xff")).is_err());
        assert_eq!(play_id(OsStr::new("1")).unwrap(), 1);
        assert_eq!(play_id(OsStr::new("4294967295")).unwrap(), u32::MAX);
    }

    fn private_play(seed: &File, ron: &Path, dir: &Path, steam: &Path) -> io::Result<Scope> {
        let scope = Scope::open(seed, ron.as_os_str(), dir.as_os_str(), steam.as_os_str())?;
        scope.with_play(Some(OsStr::new("1299360")), seed, ron)
    }

    #[test]
    fn private_play_requires_an_exclusive_scope_and_keeps_both_queue_modes() {
        fixture(|seed, ron, dir, steam| {
            assert!(Scope::select(seed, ron.as_os_str(), None, None, None).is_err());
            let normal = Scope::open(seed, ron.as_os_str(), dir.as_os_str(), steam.as_os_str())
                .unwrap()
                .with_play(None, seed, ron)
                .unwrap();
            assert!(!normal.play_active());
            assert!(normal.play_root(1299360).unwrap().is_none());
            contents(&normal.directory, None).unwrap();
            assert!(private_play(seed, ron, dir, steam).is_err());
            drop(normal);
            let transfer = private_play(seed, ron, dir, steam).unwrap();
            assert_eq!(transfer.downloads(), Some(transfer.root()));
            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            let open_cloud = || Scope::select(seed, ron.as_os_str(), None, Some(cloud.as_os_str()), None);
            // An existing private-play scope must still exclude the other
            // mode. The previous test held both concurrently, which was the bug.
            assert!(open_cloud().is_err());
            let check_play = |scope: &Scope, queue: &Path| {
                assert!(scope.play_active());
                assert!(scope.play_root(0).is_err());
                assert!(scope.play_root(413150).is_err());
                let root = scope.play_root(1299360).unwrap().unwrap();
                assert_eq!(root, queue.join("play-1299360"));
                assert_eq!(fs::read_dir(&root).unwrap().count(), 12);
                for name in PLAY_DIRS {
                    let d = root.join(name);
                    assert_eq!(fs::symlink_metadata(&d).unwrap().mode() & 0o7777, 0o700);
                    assert_eq!(fs::read_dir(d).unwrap().count(), 0);
                }
                fs::write(root.join("home").join("test"), b"fixture").unwrap();
                assert_eq!(scope.play_root(1299360).unwrap(), Some(root));
                let marker = scope.root().join("cloud-pending-17-1299360.hold");
                scope.check_write(&marker).unwrap();
                super::super::write_in_private_dir(&scope.root(), &marker, b"held").unwrap();
                assert_eq!(scope.read(&marker).unwrap(), b"held");
            };
            check_play(&transfer, dir);
            drop(transfer);
            // Different, still-empty mode is now eligible; the previously
            // used directory is not silently cleared or reused.
            let scoped = open_cloud().unwrap().with_play(Some(OsStr::new("1299360")), seed, ron).unwrap();
            assert!(scoped.downloads().is_none());
            check_play(&scoped, &cloud);
            assert!(private_play(seed, ron, dir, steam).is_err());
            drop(scoped);
            assert!(private_play(seed, ron, dir, steam).is_err());
            assert!(open_cloud().is_err());
            assert_eq!(fs::read(ron).unwrap(), b"()");
            let common = steam.join("steamapps/common");
            assert_eq!(fs::read_dir(common).unwrap().count(), 0);
        });
    }

    #[test]
    fn session_lock_excludes_both_modes_with_independent_seed_fds_and_releases_on_drop_or_error() {
        fixture(|seed, ron, transfers, steam| {
            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            // Separate open-file descriptions, as in independent processes.
            let second_seed = File::open(ron).unwrap();
            let open_transfer = || Scope::open(seed, ron.as_os_str(), transfers.as_os_str(), steam.as_os_str());
            let open_cloud = || Scope::select(&second_seed, ron.as_os_str(), None, Some(cloud.as_os_str()), None);
            let parent = ron.parent().unwrap();
            let transfer = open_transfer().unwrap();
            assert!(open_cloud().is_err(), "Cloud must not share the seeded state with Transfers");
            assert!(open_transfer().is_err());
            let parent_probe = File::open(parent).unwrap();
            let transfers_probe = File::open(transfers).unwrap();
            assert!(fs4::FileExt::try_lock(&parent_probe).is_err(), "session pin must retain its lock");
            assert!(fs4::FileExt::try_lock(&transfers_probe).is_err(), "original directory lock must remain");
            drop(transfer);
            let cloud_scope = open_cloud().unwrap();
            assert!(open_transfer().is_err(), "Transfers must not share the seeded state with Cloud");
            assert!(open_cloud().is_err());
            let cloud_probe=File::open(&cloud).unwrap();
            assert!(fs4::FileExt::try_lock(&cloud_probe).is_err(), "Cloud directory lock must remain");
            assert!(fs4::FileExt::try_lock(&parent_probe).is_err());
            drop(cloud_scope);
            // A legacy mode-directory lock can independently reject admission.
            // A failure after acquiring the common pin must not leak that lock.
            fs4::FileExt::try_lock(&transfers_probe).unwrap();
            assert!(open_transfer().is_err());
            let cloud_again=open_cloud().unwrap();
            drop(cloud_again);
            drop(transfers_probe);
            let transfer_again=open_transfer().unwrap();
            drop(transfer_again);
            fs4::FileExt::try_lock(&parent_probe).unwrap();
            assert!(open_cloud().is_err());
            assert!(open_transfer().is_err());
            drop(parent_probe);
            let final_cloud=open_cloud().unwrap();
            // No state/marker was written by these admission checks.
            assert_eq!(fs::read(ron).unwrap(), b"()");
            contents(&final_cloud.directory,None).unwrap();
            assert_eq!(fs::read_dir(transfers).unwrap().count(),0);
        });
    }

    #[test]
    fn private_play_rejects_invalid_requests_and_stale_entries_before_creation() {
        fixture(|seed, ron, dir, steam| {
            let open = || Scope::open(seed, ron.as_os_str(), dir.as_os_str(), steam.as_os_str());
            let invalid = open().unwrap().with_play(Some(OsStr::new("0")), seed, ron);
            assert!(invalid.is_err());
            let pending = open().unwrap();
            symlink(steam, dir.join("play-1299360")).unwrap();
            let stale = pending.with_play(Some(OsStr::new("1299360")), seed, ron);
            assert!(stale.is_err());
            assert!(open().is_err());
            assert!(!steam.join("client-source").exists());
        });
    }

    #[test]
    fn private_play_revalidates_pins_and_never_disables_itself_on_error() {
        for attack in [
            "queue", "play", "child", "link", "hard", "mount", "mode", "seed",
        ] {
            fixture(|seed, ron, dir, steam| {
                let mut scope = private_play(seed, ron, dir, steam).unwrap();
                let root = scope.play_root(1299360).unwrap().unwrap();
                let target = root.join("client-data");
                match attack {
                    "queue" | "play" | "child" => {
                        let path = match attack {
                            "queue" => dir,
                            "play" => root.as_path(),
                            _ => target.as_path(),
                        };
                        fs::rename(path, path.with_file_name("old")).unwrap();
                        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
                    }
                    "link" => {
                        fs::rename(&target, root.join("old")).unwrap();
                        symlink(steam, &target).unwrap();
                    }
                    "hard" => {
                        let src = root.join("tmp/test");
                        fs::write(&src, b"fixture").unwrap();
                        fs::hard_link(src, root.join("extra")).unwrap();
                    }
                    "mount" => scope.play.as_mut().unwrap().mount = 0,
                    "mode" => {
                        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap()
                    }
                    "seed" => fs::hard_link(ron, dir.join("alias")).unwrap(),
                    _ => unreachable!(),
                }
                assert!(scope.play_root(1299360).is_err(), "{attack}");
                assert!(scope.play_active());
            });
        }
    }

    #[test]
    fn w121_private_parent_requires_live_generation_and_matching_app() {
        fixture(|seed, ron, dir, steam| {
            let normal = Scope::open(seed, ron.as_os_str(), dir.as_os_str(), steam.as_os_str()).unwrap();
            assert!(normal.play_runtime(1299360).is_err());
            drop(normal);
            let scope = private_play(seed, ron, dir, steam).unwrap();
            assert!(scope.play_runtime(1299360).is_ok());
            assert!(scope.play_runtime(0).is_err());
            assert!(scope.play_runtime(843810).is_err());
            let home = dir.join("play-1299360/home");
            fs::rename(&home, dir.join("old-home")).unwrap();
            symlink(steam, home).unwrap();
            assert!(scope.play_runtime(1299360).is_err());
            assert!(scope.play_active());
        });
    }

    // QA_TRANSFERS is intentionally process-lifetime. Never mutate a test
    // runner's environment or reuse its live caches for this integration test.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn w121_private_parent_live_routes_never_touch_disk_or_exported_overrides() {
        use crate::runtime_config as cfg;
        const APP: u32 = 1299360;
        const CHILD: &str = "AURORA_TEST_W121_PRIVATE_PARENT";
        const FILTER: &str = "store::qa_transfers::tests::w121_private_parent_live_routes_never_touch_disk_or_exported_overrides";
        let Some(home) = std::env::var_os(CHILD) else {
            let isolated = tempfile::Builder::new().prefix("aurora-w121-fake-config-")
                .permissions(fs::Permissions::from_mode(0o700)).tempdir_in("/tmp").unwrap();
            fs::set_permissions(isolated.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", FILTER, "--test-threads=1", "--nocapture"])
                .env_clear()
                .env(CHILD, isolated.path())
                .env("HOME", isolated.path())
                .env("XDG_CONFIG_HOME", isolated.path())
                .env("XDG_DATA_HOME", isolated.path().join("fixture-data"))
                .env("STEAM_ROOT", isolated.path().join("fixture-steam"))
                // The test-only store profile uses tempfile::Builder::tempdir();
                // constrain it to this subprocess's private root, not global /tmp.
                .env("TMPDIR", isolated.path())
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("W121_PRIVATE_PARENT_OK"));
            return;
        };

        fixture(|seed, ron, transfers, steam| {
            let isolated = Path::new(&home);
            assert_eq!(isolated.parent(), Some(Path::new("/tmp")));
            assert!(isolated.file_name().unwrap().to_str().unwrap().starts_with("aurora-w121-fake-config-"));
            assert_eq!(isolated.canonicalize().unwrap(), isolated);
            assert_eq!(std::env::temp_dir(), isolated);
            crate::compat::register_private_selection_fixtures(
                &isolated.join("fixture-steam"), &["GE-Proton11-7-aarch64", "other-tool"]);

            // The real QA queue gate requires literal top-level /tmp/agy-qa-*
            // siblings. These remain independently generated 0700 private
            // fixture roots; nesting them under TMPDIR would fail the real gate.
            let private = ron.parent().unwrap();
            let group = steam.parent().unwrap().parent().unwrap();
            assert_eq!(private.parent(), Some(Path::new("/tmp")));
            assert_eq!(group.parent(), Some(Path::new("/tmp")));
            for root in [isolated, private, group, steam.parent().unwrap(), steam, transfers] {
                assert_eq!(root.canonicalize().unwrap(), root);
                let meta = fs::symlink_metadata(root).unwrap();
                assert!(meta.is_dir());
                owned(&meta, 0o700).unwrap();
            }

            let base = super::super::config_dir_for_read();
            assert!(base.starts_with(isolated) && !base.exists());
            let disk = cfg::AppRuntimeConfig {
                compat_tool: Some("existing".into()),
                ..Default::default()
            };
            cfg::save_to(&base, APP, &disk).unwrap();
            let path = cfg::config_path_in(&base, APP);
            let bytes = fs::read(&path).unwrap();
            assert_eq!(cfg::get(APP), disk); // Deliberately prime the ordinary cache.
            crate::set_app_protons([(APP, "legacy".to_owned())].into());
            let old_map = crate::app_protons();
            use crate::odin_display::{self, Choice};
            odin_display::load([(APP, Choice::Xwayland)].into());
            let old_display = odin_display::save();

            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            let scope = Scope::select(seed, ron.as_os_str(), None, Some(cloud.as_os_str()), None)
                .unwrap().with_play(Some(OsStr::new("1299360")), seed, ron).unwrap();
            assert!(super::super::QA_TRANSFERS.set(scope).is_ok());
            assert!(cfg::get(APP).is_default());
            assert_eq!(crate::app_proton(APP), None);
            assert_eq!(odin_display::choice(APP), Choice::default());
            odin_display::set(APP, Choice::Unchanged);
            assert_eq!(odin_display::choice(APP), Choice::Unchanged);
            assert_eq!(odin_display::save(), old_display);
            assert!(cfg::set_compat_tool(APP, Some("aurora-w121-fixture-not-installed".into()))
                .unwrap_err().to_string().contains("not installed"));
            assert!(cfg::get(APP).compat_tool.is_none());
            cfg::set_compat_tool(APP, Some("GE-Proton11-7-aarch64".into())).unwrap();
            assert_eq!(crate::app_proton(APP).as_deref(), Some("GE-Proton11-7-aarch64"));
            cfg::edit_display_preferences(APP, |p| p.prefer_direct_scanout = Some(false)).unwrap();
            cfg::reset_compat_preference(APP).unwrap();
            assert_eq!(crate::app_proton(APP), None);
            assert_eq!(cfg::display_preferences(APP).prefer_direct_scanout, Some(false));
            crate::set_app_proton(APP, Some("other-tool".into()));
            assert_eq!(cfg::get(APP).compat_tool.as_deref(), Some("other-tool"));
            assert!(cfg::reset_compat_preference_in(&base, APP).is_err());
            assert!(cfg::save(843810, disk.clone()).is_err());
            assert!(!cfg::config_path_in(&base, 843810).exists());

            // Alter the seed during an edit: do not publish the staged value.
            let alias = cloud.join("alias");
            assert!(cfg::edit_display_preferences(APP, |p| {
                p.prefer_direct_scanout = Some(true);
                fs::hard_link(ron, &alias).unwrap();
            }).is_err());
            assert!(cfg::get(APP).is_default());
            assert_eq!(crate::app_proton(APP), None);
            assert!(cfg::reset_compat_preference(APP).is_err());
            assert_eq!(crate::app_protons(), old_map);
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert_eq!(fs::read(ron).unwrap(), b"()");
        });
        println!("W121_PRIVATE_PARENT_OK");
    }

    #[test]
    fn w115_cloud_private_play_uses_the_locked_cloud_download_queue() {
        fixture(|seed, ron, transfers, _steam| {
            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            let scope = Scope::select(seed, ron.as_os_str(), None, Some(cloud.as_os_str()), None)
                .unwrap()
                .with_play(Some(OsStr::new("1299360")), seed, ron)
                .unwrap();

            let root = scope.download_queue_dir().unwrap();
            assert_eq!(root, scope.root());
            assert_eq!(fs::read_link(&root).unwrap(), cloud);
            let name = "downloads-17.json";
            let other = transfers.join(name); // Synthetic, outside the selected FD.
            fs::write(&other, b"existing queue").unwrap();
            let path = root.join(name);
            assert_eq!(scope.read(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
            assert!(scope.read(&other).is_err());
            assert!(scope.check_write(&other).is_err());
            scope.check_write(&path).unwrap();
            super::super::write_in_private_dir(&root, &path, b"private queue").unwrap();
            assert_eq!(scope.read(&path).unwrap(), b"private queue");
            assert_eq!(fs::read(&other).unwrap(), b"existing queue");

            fs::set_permissions(&cloud, fs::Permissions::from_mode(0o750)).unwrap();
            assert_eq!(scope.download_queue_dir(), Some(root));
            assert!(scope.read(&path).is_err());
            assert!(scope.check_write(&path).is_err());
        });
    }

    #[test]
    fn w115_plain_cloud_and_transfers_keep_their_download_routes() {
        fixture(|seed, ron, transfers, steam| {
            let cloud = ron.with_file_name("cloud");
            fs::DirBuilder::new().mode(0o700).create(&cloud).unwrap();
            let open_cloud = || Scope::select(seed, ron.as_os_str(), None, Some(cloud.as_os_str()), None);
            let plain = open_cloud().unwrap().with_play(None, seed, ron).unwrap();
            assert!(plain.download_queue_dir().is_none());
            drop(plain);
            assert!(open_cloud().unwrap().with_play(Some(OsStr::new("0")), seed, ron).is_err());
            assert!(Scope::select(seed, ron.as_os_str(), None, Some(cloud.as_os_str()), Some(steam.as_os_str())).is_err());

            for play in [None, Some(OsStr::new("1299360"))] {
                let scope = Scope::open(seed, ron.as_os_str(), transfers.as_os_str(), steam.as_os_str())
                    .unwrap()
                    .with_play(play, seed, ron)
                    .unwrap();
                assert_eq!(scope.download_queue_dir(), Some(scope.root()));
            }
        });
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
