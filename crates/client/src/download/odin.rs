//! Odin installs always carry the identity confirmed at selection or library
//! discovery. Never turn an update into a fresh install after media removal.
use super::{AppId, InstallRequest, OwnedApp};
use local::odin_storage::{self, CheckedLibrary, GameTarget, LibraryId, Space, StorageError};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    library: LibraryId,
    folder: String,
    update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) release: Option<super::auto_guard::Release>,
    #[serde(skip)]
    pub(crate) retry: Option<u64>,
    // Captured only by a human install command. This is not a dispatch ticket:
    // dispatch still needs owner-scoped current metadata and the same marker.
    #[serde(skip)]
    pub(crate) pending_retry: Option<u64>,
}

impl Target {
    pub(super) fn restorable(&self) -> bool {
        self.library.can_restore()
    }

    pub fn location(&self) -> (&Path, &Path) {
        (self.library.canonical_root(), self.library.mount_point())
    }

    pub(super) fn matches_update_volume(&self, volume: &LibraryId) -> bool {
        self.update && self.library == *volume
    }

    pub fn library_root(&self) -> &Path {
        self.library.root()
    }

    /// Whether this target sits on removable media (e.g. microSD under `/run/media`, `/media`, or `/mnt`).
    pub fn is_removable(&self) -> bool {
        odin_storage::is_removable_path(self.library.root())
            || odin_storage::is_removable_path(self.library.mount_point())
    }

    /// Enforce strict dual-library pinning: never let an SD/external install
    /// request resolve to `request.steam_root` (internal storage) or a mismatched library.
    pub(super) fn verify_no_fallback(&self, request: &InstallRequest) -> Result<(), StorageError> {
        if self.library.root() != request.library {
            return Err(StorageError::LibraryChanged);
        }
        if request.library != request.steam_root
            && (self.library.canonical_root() == request.steam_root
                || self.library.canonical_root().starts_with(&request.steam_root))
        {
            return Err(StorageError::LibraryChanged);
        }
        Ok(())
    }

    /// A reconnect is not a request to refresh/rebind a drive. Check the same
    /// pinned identity; a replaced or unavailable library requires manual review.
    pub(super) fn check_reconnect(request: &InstallRequest) -> Result<(), StorageError> {
        let old = request.target.as_ref().ok_or(StorageError::ConfirmationRequired)?;
        if !old.restorable() { return Err(StorageError::ConfirmationRequired); }
        old.verify_no_fallback(request)?;
        old.check(request.app_id)
    }

    /// Refresh only the identity of the original, explicitly reviewed library.
    /// Never infer a different install mode, directory, or fallback location.
    pub(super) fn review(request: &InstallRequest) -> Result<Self, StorageError> {
        let old = request.target.as_ref().ok_or(StorageError::ConfirmationRequired)?;
        old.verify_no_fallback(request)?;
        let preview = odin_storage::preview(&request.library, Some(old.library.mount_point()));
        let (library, _) = odin_storage::ensure_no_fallback_target(&request.library, preview, &request.steam_root)?;
        if library.canonical_root() != old.library.canonical_root() || library.mount_point() != old.library.mount_point() {
            return Err(StorageError::LibraryChanged);
        }
        // Reviewing storage is not permission to revive a previously dismissed release.
        let candidate = Self { library, retry: None, pending_retry: None, ..old.clone() };
        candidate.check(request.app_id)?;
        Ok(candidate)
    }


    pub fn new(library: LibraryId, app: &OwnedApp) -> Result<Self, StorageError> {
        let folder = super::install_folder_name(app).map_err(|_| StorageError::UnsafeDirectory)?;
        let target = Self { library, folder, update: false, release: None, retry: None, pending_retry: None };
        target.check(app.app_id)?;
        Ok(target)
    }

    /// Use the recorded directory even when current app metadata renamed it.
    pub fn update(game: &model::InstalledGame) -> Result<Self, StorageError> {
        let library = odin_storage::scanned_library(&game.library)?;
        let folder = game.install_dir.file_name().and_then(|s| s.to_str()).ok_or(StorageError::UnsafeDirectory)?;
        if game.install_dir != game.library.join("steamapps/common").join(folder) {
            return Err(StorageError::UnsafeDirectory);
        }
        let target = Self { library, folder: folder.to_owned(), update: true, release: None, retry: None, pending_retry: None };
        target.check(game.app_id)?;
        Ok(target)
    }

    pub(crate) fn same_selection(&self, other: &Self) -> bool {
        self.library == other.library && self.folder == other.folder && self.update == other.update
            && (other.release.is_none() || self.release == other.release)
    }

    /// An incomplete negative DLC receipt is harmless only on the verified,
    /// explicitly fresh destination. The worker rechecks it before any disk use.
    pub(crate) fn checked_fresh(&self, req: &InstallRequest) -> bool {
        !self.update && self.verify_no_fallback(req).is_ok() && self.check(req.app_id).is_ok()
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn check(&self, app_id: AppId) -> Result<(), StorageError> {
        let p = inspect(self.library.root(), app_id, self)?;
        p.guard.space().require_peak(Some(0))
    }
}

/// Checked again at dispatch: a delayed UI command cannot escape a window
/// that closed after the reconnect event. The normal worker applies the live cap.
pub(super) fn allows_network_recovery() -> bool {
    let policy = super::active_throttle_policy();
    super::schedule::allows(&policy, super::schedule::local_now)
}

pub(super) struct Placement {
    guard: CheckedLibrary,
    pub apps: PathBuf,
    pub folder: String,
    pub game: Option<File>,
}

fn fd(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn matches_install(text: &str, app_id: AppId, folder: &str) -> bool {
    local::manage::matches_selected_install(text, app_id, folder)
}

fn regular(path: &Path) -> Result<bool, StorageError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(StorageError::UnsafeDirectory),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(StorageError::PermissionDenied),
        Err(_) => Err(StorageError::Unavailable),
    }
}

fn receipt(apps: &Path, id: AppId) -> PathBuf {
    apps.join(format!(".aurora-install-{id}"))
}

fn stamp(file: &File, folder: &str) -> io::Result<String> {
    Ok(format!("{}\n{folder}", file.metadata()?.ino()))
}

fn inspect(root: &Path, id: AppId, target: &Target) -> Result<Placement, StorageError> {
    let guard = odin_storage::recheck(root, Some(&target.library))?;
    let apps = fd(guard.steamapps());
    let acf = apps.join(format!("appmanifest_{id}.acf"));
    let present = regular(&acf)?;
    let folder = &target.folder;
    let game = if target.update {
        if !present || !matches_install(&fs::read_to_string(acf).map_err(|_| StorageError::Unavailable)?, id, folder) {
            return Err(StorageError::LibraryChanged);
        }
        guard.check_game(folder, GameTarget::Existing)?
    } else {
        if present {
            return Err(StorageError::Occupied);
        }
        match guard.check_game(folder, GameTarget::Fresh) {
            Err(StorageError::Occupied) => {
                // Only resume a directory we previously created for this app.
                let game = guard.check_game(folder, GameTarget::Existing)?.ok_or(StorageError::GameMissing)?;
                let mark = receipt(&apps, id);
                if !regular(&mark)? || fs::read_to_string(mark).ok() != Some(stamp(&game, folder).map_err(|_| StorageError::Unavailable)?) {
                    return Err(StorageError::Occupied);
                }
                Some(game)
            }
            other => other?,
        }
    };
    Ok(Placement { guard, apps, folder: folder.clone(), game })
}

pub(super) fn open(req: &InstallRequest) -> Result<Placement, StorageError> {
    let target = req.target.as_ref().ok_or(StorageError::ConfirmationRequired)?;
    target.verify_no_fallback(req)?;
    inspect(&req.library, req.app_id, target)
}

// A disconnect or gameplay tick can race the final publication barrier.
// Under the same phase lock used by the installer, apply policy only to a
// live transfer. This never starts a worker or changes its pinned target.
pub(super) fn with_pause_window(p: &depot::Progress, reconcile: impl FnOnce() -> bool) -> bool {
    use std::sync::atomic::Ordering;
    let phase = p.phase.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*phase, depot::Phase::Finishing | depot::Phase::Done)
        || p.cancel.load(Ordering::Acquire) || p.ended.load(Ordering::Acquire)
    {
        return false;
    }
    reconcile()
}

// O_PATH pins steamapps but cannot itself be locked. Reopen through
// that handle, never through a second lookup of the mount path.
fn lock_directory(directory: &File) -> Result<std::sync::Arc<File>, StorageError> {
    let anchor = File::open(fd(directory)).map_err(|_| StorageError::Unavailable)?;
    fs4::FileExt::try_lock(&anchor).map_err(|error| match error {
        fs4::TryLockError::WouldBlock => StorageError::DownloadBusy,
        fs4::TryLockError::Error(_) => StorageError::Unavailable,
    })?;
    Ok(std::sync::Arc::new(anchor))
}

/// A cancelled install may still own the directory while blocking writes drain.
pub(crate) fn reserve_library(id: &LibraryId) -> Result<std::sync::Arc<File>, StorageError> {
    let checked = odin_storage::recheck(id.root(), Some(id))?;
    lock_directory(checked.steamapps())
}

pub(super) fn open_writer(req: &InstallRequest) -> Result<(Placement, std::sync::Arc<File>), StorageError> {
    let target = req.target.as_ref().ok_or(StorageError::ConfirmationRequired)?;
    target.verify_no_fallback(req)?;
    let checked = odin_storage::recheck(&req.library, Some(&target.library))?;
    let writer = lock_directory(checked.steamapps())?;
    // Revalidate the install receipt and manifest under the lock. All paths
    // passed to blocking workers must use the descriptor shared with them.
    let mut placement = open(req)?;
    // The mount may have changed between the first recheck and taking
    // the directory lock. Never combine the new placement's game/receipt
    // with a descriptor for the old library.
    let pinned = writer.metadata().map_err(|_| StorageError::Unavailable)?;
    let checked = placement.guard.steamapps().metadata().map_err(|_| StorageError::Unavailable)?;
    if (pinned.dev(), pinned.ino()) != (checked.dev(), checked.ino()) {
        return Err(StorageError::LibraryChanged);
    }
    placement.apps = fd(&writer);
    Ok((placement, writer))
}

/// A sparse .sirpart's logical length is not allocated space. Only account
/// for blocks already allocated to this exact regular, same-length part.
fn additional(size: u64, old: Option<(u64, u64)>, unit: u64) -> u64 {
    match old {
        Some((length, allocated)) if length == size && unit != 0 => size.saturating_sub(allocated / unit * unit),
        _ => size,
    }
}

fn peak(space: Space, parts: &[(PathBuf, u64)]) -> Result<(), StorageError> {
    let mut sizes = Vec::with_capacity(parts.len());
    for (part, size) in parts {
        let old = if regular(part)? {
            let m = fs::symlink_metadata(part).map_err(|_| StorageError::Unavailable)?;
            Some((m.len(), m.blocks().saturating_mul(512)))
        } else {
            None
        };
        sizes.push(additional(*size, old, space.allocation_unit));
    }
    // At least one extra allocation for the new app manifest.
    space.require_staging(sizes, space.allocation_unit)?;
    Ok(())
}

pub(super) fn before_write(req: &InstallRequest, parts: &[(PathBuf, u64)]) -> depot::Result<()> {
    let error = |e: StorageError| depot::Error::Io(io::Error::other(e));
    let p = open(req).map_err(error)?;
    peak(p.guard.space(), parts).map_err(error)?;
    if p.game.is_none() {
        if p.guard.common().is_none() {
            fs::create_dir(p.apps.join("common"))?;
        }
        let current = odin_storage::recheck(&req.library, req.target.as_ref().map(|t| &t.library)).map_err(error)?;
        let common = current.common().ok_or_else(|| error(StorageError::Unavailable))?;
        let dir = fd(common).join(&p.folder);
        fs::create_dir(&dir)?;
        let game = current.check_game(&p.folder, GameTarget::Existing).map_err(error)?.ok_or_else(|| error(StorageError::GameMissing))?;
        if let Err(err) = replace(&receipt(&p.apps, req.app_id), stamp(&game, &p.folder)?.as_bytes()) {
            // Only our just-created empty directory is eligible here.
            let _ = fs::remove_dir(&dir);
            return Err(err.into());
        }
    }
    Ok(())
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("aurora-{}-{serial}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all()).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(super) fn publish(req: &InstallRequest, text: &str) -> io::Result<()> {
    let p = open(req).map_err(io::Error::other)?;
    if p.game.is_none() || !matches_install(text, req.app_id, &p.folder) {
        return Err(io::Error::other(StorageError::LibraryChanged));
    }
    replace(&p.apps.join(format!("appmanifest_{}.acf", req.app_id)), text.as_bytes())?;
    if req.target.as_ref().is_some_and(|t| !t.update) {
        let _ = fs::remove_file(receipt(&p.apps, req.app_id));
    }
    Ok(())
}

// Only the exact reviewed Lepton install calls this mandatory cache path.
// It uses the existing scanned Steam root, never the game volume fallback;
// keep the cache directory pinned and verify the caller's exact bytes both
// through that pin and through the current named directory before ACF publish.
pub(super) fn cache_required_manifest(
    req: &InstallRequest, manifest: &depot::Manifest,
    verify: impl Fn(&File) -> depot::Result<()>,
) -> depot::Result<()> {
    use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
    let storage = |e: StorageError| depot::Error::Io(io::Error::other(e));
    let id = odin_storage::scanned_library(&req.steam_root).map_err(storage)?;
    let root = odin_storage::recheck(&req.steam_root, Some(&id)).map_err(storage)?;
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let open_root = |checked: &CheckedLibrary| -> depot::Result<File> {
        let base = File::from(openat2(CWD, id.canonical_root(), flags, Mode::empty(),
            ResolveFlags::NO_SYMLINKS).map_err(io::Error::from)?);
        // Confirm this parent contains precisely the pinned discovered steamapps.
        let apps = File::from(openat2(&base, "steamapps", flags, Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS).map_err(io::Error::from)?);
        let a = apps.metadata()?;
        let b = checked.steamapps().metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(depot::Error::Format("Lepton cache root identity changed".into()));
        }
        Ok(base)
    };
    let base = open_root(&root)?;
    let cache = fd(&base).join("depotcache");
    depot::install::ensure_real_dir(&cache)?;
    if !cache.exists() {
        fs::create_dir(&cache)?;
    }
    let open_cache = |root: &File| -> depot::Result<File> {
        // Match repair's no-symlink, no-cross-mount source gate.
        let directory = File::from(openat2(root, "depotcache", flags, Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV)
            .map_err(io::Error::from)?);
        let meta = directory.metadata()?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o002 != 0 {
            return Err(depot::Error::Format("Lepton cache directory identity changed".into()));
        }
        Ok(directory)
    };
    let pinned = open_cache(&base)?;
    // A retry may already have the exact evidence. Do not rewrite it or
    // charge another allocation. If a replacement is needed, reject foreign
    // non-regular/symlink/hardlink entries before the existing atomic writer.
    if verify(&pinned).is_err() {
        let path = fd(&pinned).join(format!("{}_{}.manifest", manifest.depot, manifest.gid));
        if regular(&path).map_err(storage)? {
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
                return Err(depot::Error::Format("Lepton cache file identity changed".into()));
            }
        }
        replace(&path, &manifest.to_bytes())?;
    }
    verify(&pinned)?;
    let current = odin_storage::recheck(&req.steam_root, Some(&id)).map_err(storage)?;
    let live = open_cache(&open_root(&current)?)?;
    let a = pinned.metadata()?;
    let b = live.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err(depot::Error::Format("Lepton cache directory was replaced".into()));
    }
    verify(&live)
}

// Cache is optional and may be on another drive. Never recreate a missing
// root or direct cache writes into the game's library as a fallback.
pub(super) fn cache_manifests(req: &InstallRequest, manifests: &[depot::Manifest], required: Option<(u32, u64)>) {
    let Ok(id) = odin_storage::scanned_library(&req.steam_root) else { return };
    let Ok(root) = odin_storage::recheck(&req.steam_root, Some(&id)) else { return };
    let cache = fd(root.steamapps()).join("../depotcache");
    if depot::install::ensure_real_dir(&cache).is_err() || (!cache.exists() && fs::create_dir(&cache).is_err()) {
        return;
    }
    for m in manifests {
        // The required Lepton evidence has already been checked before ACF;
        // do not replace it again with an optional post-publication write.
        if required == Some((m.depot, m.gid)) { continue; }
        if let Err(e) = replace(&cache.join(format!("{}_{}.manifest", m.depot, m.gid)), &m.to_bytes()) {
            tracing::warn!("could not save depot manifest: {e}");
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_and_cancellation_never_grant_automatic_resume() {
        use std::sync::atomic::Ordering;
        let p = depot::Progress::default();
        assert!(with_pause_window(&p, || true));
        p.cancel.store(true, Ordering::Release);
        assert!(!with_pause_window(&p, || panic!("cancelled worker")));
        p.cancel.store(false, Ordering::Release);
        for phase in [depot::Phase::Finishing, depot::Phase::Done] {
            *p.phase.lock().unwrap() = phase;
            assert!(!with_pause_window(&p, || panic!("published worker")));
        }
    }

    #[test]
    fn ended_failed_transfer_ignores_late_pause_reconciliation() {
        use std::sync::atomic::Ordering;
        let p = depot::Progress::default();
        *p.phase.lock().unwrap() = depot::Phase::Downloading;
        p.paused.store(true, Ordering::Release);
        p.downloaded.store(3_072, Ordering::Release);
        p.disk_done.store(4_096, Ordering::Release);
        let before = || (
            *p.phase.lock().unwrap(),
            p.paused.load(Ordering::Acquire),
            p.downloaded.load(Ordering::Acquire),
            p.disk_done.load(Ordering::Acquire),
        );
        let expected = before();
        assert!(with_pause_window(&p, || true));
        // The worker ends on error without entering the publication phase.
        // A delayed pause/reconnect tick must not reconcile its stale state.
        p.ended.store(true, Ordering::Release);
        assert!(!with_pause_window(&p, || {
            p.paused.store(false, Ordering::Release);
            true
        }));
        assert_eq!(before(), expected);
    }

    #[test]
    fn directory_lock_survives_the_async_owner_and_does_not_create_files() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let anchor = File::options().read(true).custom_flags(libc::O_PATH).open(dir.path()).unwrap();
        let owner = lock_directory(&anchor).unwrap();
        let blocking = owner.clone();
        drop(owner);
        assert_eq!(lock_directory(&anchor).unwrap_err(), StorageError::DownloadBusy);
        drop(blocking);
        let _next = lock_directory(&anchor).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn abandoned_installer_keeps_lock_until_blocking_preflight_returns() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::time::timeout;

        let dir = tempfile::tempdir().unwrap();
        let directory = File::open(dir.path()).unwrap();
        let writer = lock_directory(&directory).unwrap();
        let root = fd(&writer);
        let progress = Arc::new(depot::Progress::default());
        let (entered, wait) = tokio::sync::oneshot::channel();
        let (release, pause) = std::sync::mpsc::channel();
        let limit = Duration::from_secs(5);
        let worker = tokio::spawn(async move {
            let game = root.join("game");
            depot::install::install_pinned(
                Arc::new(depot::Cdn::new(Vec::new())), &game, Vec::new(), progress, writer,
                move |_| {
                    entered.send(()).unwrap();
                    pause.recv_timeout(limit).unwrap();
                    // Still the original directory even after the async caller left.
                    fs::write(root.join("finished"), b"complete")?;
                    Err(depot::Error::Io(io::Error::other("end of test")))
                },
            ).await
        });
        timeout(limit, wait).await.unwrap().unwrap();
        worker.abort();
        assert!(matches!(timeout(limit, worker).await, Ok(Err(e)) if e.is_cancelled()));
        assert_eq!(lock_directory(&directory).unwrap_err(), StorageError::DownloadBusy);
        release.send(()).unwrap();
        let _next = timeout(limit, async {
            loop {
                match lock_directory(&directory) {
                    Ok(next) => break next,
                    Err(StorageError::DownloadBusy) => tokio::time::sleep(Duration::from_millis(5)).await,
                    Err(e) => panic!("writer lock failed {e:?}"),
                }
            }
        }).await.unwrap();
        assert_eq!(fs::read(dir.path().join("finished")).unwrap(), b"complete");
    }

    #[test]
    fn update_requires_the_original_app_and_folder() {
        let text = r#""AppState" { "appid" "42" "installdir" "Sample A" }"#;
        assert!(matches_install(text, 42, "Sample A"));
        assert!(!matches_install(text, 43, "Sample A"));
        assert!(!matches_install(text, 42, "Sample B"));
        assert!(!matches_install("", 42, "Sample A"));
    }

    // All data and digests are synthetic, and there are deliberately no
    // CDN endpoints. Exercise the actual ARM recorded-stage resume path.
    #[tokio::test]
    async fn wave9_interrupted_stage_credits_only_verified_chunks_across_retries() {
        use depot::manifest::{Chunk, FileEntry};
        use sha1::{Digest, Sha1};
        use std::{os::unix::fs::FileExt, sync::Arc, sync::atomic::Ordering};

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let payload = b"abcdwxyz";
        let job = || depot::DepotJob {
            depot: 5, key: vec![0; 32], old: None,
            manifest: depot::Manifest {
                depot: 5, gid: 9,
                files: vec![FileEntry {
                    name: "data.bin".into(), size: 8, sha: Sha1::digest(payload).to_vec(),
                    chunks: payload.chunks_exact(4).enumerate().map(|(i, bytes)| Chunk {
                        sha: Sha1::digest(bytes).to_vec(), offset: (i * 4) as u64,
                        size: 4, compressed: 4,
                    }).collect(),
                    directory: false, executable: false, link: None,
                }],
                ..Default::default()
            },
        };
        let parts = || {
            let g = game.clone();
            Arc::new(depot::install::owned_parts::Parts::resumable(
                7, vec![(5, 9)], depot::install::manifest_hash_for_jobs(&[job()]),
                move || Ok(File::open(&g)?),
            ))
        };
        let writer = lock_directory(&File::open(root.path()).unwrap()).unwrap();
        let attempt = |parts, progress| depot::install::install_recorded(
            Arc::new(depot::Cdn::new(Vec::new())), &game, vec![job()], progress, writer.clone(), parts, |_| Ok(()));
        let stage = game.join(parts().stage_name());
        assert!(attempt(parts(), Arc::new(depot::Progress::default())).await.is_err());
        assert!(stage.is_dir() && !game.join("data.bin").exists());
        let part = stage.join("0");
        // Crash/tear fixture: retain only one complete physical chunk and
        // one byte of the next. The actual client entry point must credit
        // that first chunk before extending the owned part to the manifest.
        let torn = fs::OpenOptions::new().write(true).open(&part).unwrap();
        torn.set_len(5).unwrap();
        torn.write_all_at(b"abcdB", 0).unwrap();
        drop(torn);
        assert_eq!(fs::metadata(&part).unwrap().len(), 5);
        // Test both the short-stage retry and the now full-length stage on
        // the next retry. No synthetic network bytes or premature publication.
        for _ in 0..2 {
            let partial = Arc::new(depot::Progress::default());
            assert!(matches!(attempt(parts(), partial.clone()).await, Err(depot::Error::NoServers)));
            assert_eq!(partial.bytes_reused.load(Ordering::Relaxed), 4);
            assert_eq!(partial.disk_done.load(Ordering::Relaxed), 4);
            assert_eq!(partial.download_total.load(Ordering::Relaxed), 4);
            assert_eq!(partial.downloaded.load(Ordering::Relaxed), 0);
            assert_eq!(partial.written.load(Ordering::Relaxed), 0);
            assert_eq!(fs::read(&part).unwrap(), b"abcdB\0\0\0");
            assert!(!game.join("data.bin").exists());
        }
        fs::OpenOptions::new().write(true).open(&part).unwrap().write_all_at(b"wxyz", 4).unwrap();
        let resumed = Arc::new(depot::Progress::default());
        let report = attempt(parts(), resumed.clone()).await.unwrap();
        assert_eq!((report.reused_bytes, report.downloaded_bytes), (8, 0));
        assert_eq!(resumed.disk_done.load(Ordering::Relaxed), 8);
        assert_eq!(resumed.downloaded.load(Ordering::Relaxed), 0);
        assert_eq!(resumed.download_total.load(Ordering::Relaxed), 0);
        assert_eq!(resumed.written.load(Ordering::Relaxed), 0);
        assert_eq!(fs::read(game.join("data.bin")).unwrap(), payload);
        assert!(!stage.exists());
    }

    #[tokio::test]
    async fn torn_recorded_update_keeps_old_files_until_all_parts_verify() {
        use depot::manifest::{Chunk, FileEntry};
        use sha1::{Digest, Sha1};
        use std::{os::unix::fs::FileExt, sync::Arc, sync::atomic::Ordering};

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let cases = [
            ("ready.bin", b"oldready", b"AAAABBBB"),
            ("torn.bin", b"oldtorn!", b"CCCCDDDD"),
        ];
        for (name, previous, _) in cases {
            fs::write(game.join(name), previous).unwrap();
        }

        let entry = |name: &str, data: &[u8]| FileEntry {
            name: name.into(),
            size: data.len() as u64,
            sha: Sha1::digest(data).to_vec(),
            chunks: data.chunks_exact(4).enumerate().map(|(i, bytes)| Chunk {
                sha: Sha1::digest(bytes).to_vec(), offset: (i * 4) as u64,
                size: 4, compressed: 4,
            }).collect(),
            directory: false, executable: false, link: None,
        };
        let job = || depot::DepotJob {
            depot: 5, key: vec![0; 32],
            old: Some(depot::Manifest {
                depot: 5, gid: 8,
                files: cases.iter().map(|&(name, old, _)| entry(name, old)).collect(),
                ..Default::default()
            }),
            manifest: depot::Manifest {
                depot: 5, gid: 9,
                files: cases.iter().map(|&(name, _, new)| entry(name, new)).collect(),
                ..Default::default()
            },
        };
        let parts = || {
            let g = game.clone();
            Arc::new(depot::install::owned_parts::Parts::resumable(
                7, vec![(5, 9)], depot::install::manifest_hash_for_jobs(&[job()]),
                move || Ok(File::open(&g)?),
            ))
        };
        let writer = lock_directory(&File::open(root.path()).unwrap()).unwrap();
        let attempt = |progress| depot::install::install_recorded(
            Arc::new(depot::Cdn::new(Vec::new())), &game, vec![job()],
            progress, writer.clone(), parts(), |_| Ok(()),
        );
        let stage = game.join(parts().stage_name());

        assert!(matches!(attempt(Arc::new(depot::Progress::default())).await, Err(depot::Error::NoServers)));
        fs::write(stage.join("0"), cases[0].2).unwrap();
        let torn = stage.join("1");
        fs::write(&torn, b"CCCCD").unwrap();

        let failed = Arc::new(depot::Progress::default());
        assert!(matches!(attempt(failed.clone()).await, Err(depot::Error::NoServers)));
        assert_eq!(failed.files_total.load(Ordering::Relaxed), 2);
        assert_eq!(failed.files_done.load(Ordering::Relaxed), 1);
        assert_eq!(failed.bytes_reused.load(Ordering::Relaxed), 12);
        assert_eq!(failed.disk_done.load(Ordering::Relaxed), 12);
        assert_eq!(failed.download_total.load(Ordering::Relaxed), 4);
        assert_eq!(failed.downloaded.load(Ordering::Relaxed), 0);
        assert_eq!(failed.written.load(Ordering::Relaxed), 0);
        // The fully verified sibling must not replace its installed copy early.
        for (name, previous, _) in cases {
            assert_eq!(fs::read(game.join(name)).unwrap().as_slice(), previous);
        }
        assert_eq!(fs::read(stage.join("0")).unwrap(), cases[0].2.as_slice());
        assert_eq!(fs::read(&torn).unwrap(), b"CCCCD\0\0\0");

        fs::OpenOptions::new().write(true).open(&torn).unwrap().write_all_at(b"DDDD", 4).unwrap();
        let ready = Arc::new(depot::Progress::default());
        let report = attempt(ready.clone()).await.unwrap();
        assert_eq!((report.reused_bytes, report.downloaded_bytes), (16, 0));
        assert_eq!(ready.files_done.load(Ordering::Relaxed), 2);
        assert_eq!(ready.download_total.load(Ordering::Relaxed), 0);
        assert_eq!(ready.written.load(Ordering::Relaxed), 0);
        for (name, _, new) in cases {
            assert_eq!(fs::read(game.join(name)).unwrap().as_slice(), new);
        }
        assert!(!stage.exists());
    }

    #[test]
    fn full_length_sparse_part_does_not_reduce_the_peak() {
        assert_eq!(additional(8192, Some((8192, 0)), 4096), 8192);
        assert_eq!(additional(8192, Some((8192, 4096)), 4096), 4096);
        assert_eq!(additional(8192, Some((4096, 4096)), 4096), 8192);
        assert_eq!(additional(8192, None, 4096), 8192);
    }

    #[test]
    fn retry_capacity_keeps_the_manifest_reserve_on_the_selected_volume() {
        let staged = [additional(8_192, Some((8_192, 4_096)), 4_096)];
        let selected = Space { available: 8_192, allocation_unit: 4_096 };
        assert_eq!(selected.require_staging(staged, selected.allocation_unit), Ok(8_192));

        // A fresh capacity measurement on the retry leaves only the
        // remaining file block, not the separate manifest allocation.
        let retry = Space { available: 4_096, ..selected };
        assert_eq!(
            retry.require_staging(staged, retry.allocation_unit),
            Err(StorageError::Insufficient { required: 8_192, available: 4_096 })
        );
    }

    #[test]
    fn verify_no_fallback_preserves_dual_libraries_and_rejects_internal_redirect() {
        let mk_req = |library: &str, canonical: &str, mount_point: &str| -> InstallRequest {
            serde_json::from_value(serde_json::json!({
                "app_id": 620,
                "library": library,
                "steam_root": "/home/odin/.local/share/Steam",
                "branch": "public",
                "language": "english",
                "skip_dlc": [],
                "target": {
                    "library": {
                        "root": library,
                        "canonical": canonical,
                        "boot": "boot-1",
                        "mount": 10,
                        "unique_mount": 20,
                        "mount_point": mount_point,
                        "device": 3,
                        "root_inode": 100,
                        "apps_inode": 101
                    },
                    "folder": "Portal 2",
                    "update": false
                }
            }))
            .unwrap()
        };

        let internal = mk_req(
            "/home/odin/.local/share/Steam",
            "/home/odin/.local/share/Steam",
            "/home/odin",
        );
        let internal_target = internal.target.as_ref().unwrap();
        assert!(internal_target.verify_no_fallback(&internal).is_ok());
        assert!(!internal_target.is_removable());

        let sd = mk_req(
            "/run/media/odin/SDCARD/SteamLibrary",
            "/run/media/odin/SDCARD/SteamLibrary",
            "/run/media/odin/SDCARD",
        );
        let sd_target = sd.target.as_ref().unwrap();
        assert!(sd_target.verify_no_fallback(&sd).is_ok());
        assert!(sd_target.is_removable());
        assert_eq!(sd_target.library_root(), Path::new("/run/media/odin/SDCARD/SteamLibrary"));

        // Redirecting an SD card request into internal storage must fail with LibraryChanged.
        let redirected = mk_req(
            "/run/media/odin/SDCARD/SteamLibrary",
            "/home/odin/.local/share/Steam/redirected",
            "/run/media/odin/SDCARD",
        );
        assert_eq!(
            redirected.target.as_ref().unwrap().verify_no_fallback(&redirected),
            Err(StorageError::LibraryChanged)
        );

        // Mismatched request.library vs target.library.root must fail with LibraryChanged.
        let mut mismatched = sd.clone();
        mismatched.library = PathBuf::from("/home/odin/.local/share/Steam");
        assert_eq!(
            mismatched.target.as_ref().unwrap().verify_no_fallback(&mismatched),
            Err(StorageError::LibraryChanged)
        );
    }
}
