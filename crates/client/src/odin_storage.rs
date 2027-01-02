//! Snapshot a move at selection time. Never substitute another mount while waiting.
use local::manage::{MovePhase, MoveStep, Progress};
use local::odin_storage::{self, GameTarget, LibraryId, StorageError};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    from: LibraryId,
    to: LibraryId,
}

/// Accepted, in-memory Move identity; never reuse an AppID as a command ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveTicket {
    owner: model::SteamId,
    login_epoch: u64,
    app: model::AppId,
    job: u64,
    selection: Selection,
    source: MoveSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MoveSource {
    app: model::AppId,
    library: PathBuf,
    folder: PathBuf,
    updated: Option<u64>,
    bytes: u64,
    state: model::InstallState,
}

impl MoveSource {
    fn from_game(g: &model::InstalledGame) -> Self {
        Self {
            app: g.app_id,
            library: g.library.clone(),
            folder: g.install_dir.clone(),
            updated: g.last_updated,
            bytes: g.size_on_disk,
            state: g.state,
        }
    }
}

/// Independent, read-only proof from configured scan roots and captured mount
/// identities. This does not authorize a move or replace live worker checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveMountProofs {
    pub source: bool,
    pub destination: bool,
}

impl MoveTicket {
    pub fn new(
        owner: model::SteamId,
        login_epoch: u64,
        app: model::AppId,
        job: u64,
        selection: Selection,
        source: &model::InstalledGame,
    ) -> Self {
        Self { owner, login_epoch, app, job, selection, source: MoveSource::from_game(source) }
    }

    pub fn owner(&self) -> model::SteamId { self.owner }
    pub fn login_epoch(&self) -> u64 { self.login_epoch }
    pub fn app(&self) -> model::AppId { self.app }
    pub fn job(&self) -> u64 { self.job }
    pub fn selection(&self) -> &Selection { &self.selection }
    pub fn source_path(&self) -> &Path { &self.source.folder }
    pub fn source_library(&self) -> &Path { &self.source.library }

    pub fn matches_session(&self, owner: model::SteamId, login_epoch: u64) -> bool {
        self.owner != 0 && self.login_epoch != 0 && self.job != 0 && self.app != 0
            && self.source.app == self.app
            && self.owner == owner && self.login_epoch == login_epoch
    }

    pub fn matches_source(&self, source: &model::InstalledGame) -> bool {
        self.app == source.app_id && self.source == MoveSource::from_game(source)
    }

    fn destination_folder(&self, library: &Path) -> Option<PathBuf> {
        Some(library.join("steamapps/common").join(self.source_path().file_name()?))
    }

    /// The moved installation retains the original copy fingerprint. A
    /// duplicate or another manifest at the same destination is not proof.
    pub fn matches_destination(&self, game: &model::InstalledGame) -> bool {
        let library = self.selection.destination_requested();
        if game.app_id != self.app || game.library.as_path() != library
            || self.destination_folder(library).as_ref() != Some(&game.install_dir) { return false; }
        let mut original = game.clone();
        original.library = self.source_library().to_path_buf();
        original.install_dir = self.source_path().to_path_buf();
        self.matches_source(&original)
    }

    pub fn scanned_destination<'a>(&self, installations: &'a [model::InstalledGame]) -> Option<&'a model::InstalledGame> {
        let target = self.destination_folder(self.selection.destination_requested())?;
        let mut rows = installations.iter().filter(|game| game.install_dir == target);
        let game = rows.next()?;
        (rows.next().is_none() && self.matches_destination(game)).then_some(game)
    }

    /// A terminal result describes the originating move, never an arbitrary
    /// path from the AppID-only compatibility notification. The captured
    /// requested and canonical destination are the only valid report paths.
    pub fn matches_report(&self, report: &local::manage::MoveReport) -> bool {
        let dest = report.to_library.as_path();
        report.app_id == self.app && report.from_library.as_path() == self.source_library()
            && (dest == self.selection.destination_requested() || dest == self.selection.destination())
            && self.destination_folder(dest).as_ref() == Some(&report.new_install_dir)
    }

    /// Completion is an inventory claim, so compare both original volumes
    /// against the exact published inventory and the current discovery cache.
    /// No filesystem probe is performed here.
    pub fn observed_mounts_for_local(&self, local: &local::LocalState) -> MoveMountProofs {
        self.observed_mounts_with(&local.libraries, &local.incomplete_scans, |root| local.scanned_library(root))
    }

    /// Read both endpoints independently from discovery, without probing disk.
    pub fn observed_mounts(&self, roots: &[PathBuf], incomplete: &[PathBuf]) -> MoveMountProofs {
        self.observed_mounts_with(roots, incomplete, odin_storage::scanned_library)
    }

    /// Read-only projection using a supplied already-discovered volume lookup.
    /// The actor/worker still must independently check the live mounts; this
    /// value never authorizes file operations.
    pub fn observed_mounts_with(
        &self,
        roots: &[PathBuf],
        incomplete: &[PathBuf],
        lookup: impl Fn(&Path) -> Result<LibraryId, StorageError>,
    ) -> MoveMountProofs {
        // An incomplete scan under either name invalidates alias evidence.
        let proof = |id: &LibraryId| {
            roots.iter().any(|root| root == id.root())
                && !incomplete.iter().any(|root| root == id.root() || root == id.canonical_root())
                && library_matches_discovery(id, &lookup)
        };
        MoveMountProofs {
            source: self.source.library == self.selection.from.root() && proof(&self.selection.from),
            destination: proof(&self.selection.to),
        }
    }

    /// Snapshot check for UI and actor only. The worker must retain both original
    /// volume locks and perform live mount checks before publishing or retiring files.
    pub fn mounts_current(&self) -> bool {
        self.source.library == self.selection.from.root()
            && self.selection.matches_discovery(odin_storage::scanned_library)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveSnapshot {
    pub ticket: MoveTicket,
    pub phase: MovePhase,
    pub done_bytes: u64,
    pub total_bytes: u64,
    storage_failure: Option<StorageError>,
}

impl MoveSnapshot {
    pub fn read(ticket: MoveTicket, progress: &Progress) -> Self {
        use std::sync::atomic::Ordering;
        // Acquire the worker's phase before reading its counters: Copying
        // publishes the walked total, and a terminal phase publishes the
        // final counters. An acquire after the loads cannot order them.
        let phase = progress.move_phase();
        Self {
            ticket,
            phase,
            done_bytes: progress.done_bytes.load(Ordering::Relaxed),
            total_bytes: progress.total_bytes.load(Ordering::Relaxed),
            storage_failure: None,
        }
    }

    pub fn storage_failure(&self) -> Option<StorageError> {
        self.storage_failure
    }

    pub(crate) fn terminal(ticket: MoveTicket, progress: &Progress, failure: Option<&MoveFailure>) -> Self {
        let mut snapshot = Self::read(ticket, progress);
        snapshot.record_worker_failure(failure);
        snapshot
    }

    fn record_worker_failure(&mut self, failure: Option<&MoveFailure>) {
        if let Some(failure) = failure {
            // Locks, source checks and Prepare can fail before the local mover
            // sets a phase. An Err there is terminal, not evidence of rollback.
            if !self.phase.is_terminal() {
                self.phase = MovePhase::Failed;
            }
            // The worker's real cancellation/completion takes precedence.
            if self.phase == MovePhase::Failed {
                self.storage_failure = failure.storage;
            }
        }
    }
}

/// Keep the machine-readable reason through the actor without changing
/// the legacy completion/rescan event's error text.
#[derive(Debug)]
pub(crate) struct MoveFailure {
    storage: Option<StorageError>,
    message: String,
}

impl MoveFailure {
    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<String> for MoveFailure {
    fn from(message: String) -> Self {
        Self { storage: None, message }
    }
}

impl From<&'static str> for MoveFailure {
    fn from(message: &'static str) -> Self {
        message.to_owned().into()
    }
}

impl From<StorageError> for MoveFailure {
    fn from(error: StorageError) -> Self {
        Self { storage: Some(error), message: error.to_string() }
    }
}

fn checked_move_storage_failure(step: MoveStep, error: StorageError) -> StorageError {
    match (step, error) {
        // Full is a measured zero, unlike SpaceUnknown. Copy gives the real
        // walked byte count, including manifests and Workshop content.
        (MoveStep::Copy(required), StorageError::Full) if required > 0 => {
            StorageError::Insufficient { required, available: 0 }
        }
        (_, error) => error,
    }
}

fn library_matches_discovery(
    selected: &LibraryId,
    lookup: impl Fn(&Path) -> Result<LibraryId, StorageError>,
) -> bool {
    lookup(selected.root()).is_ok_and(|current| selected.check(selected.root(), &current).is_ok())
}

fn distinct(from: &Path, to: &Path) -> Result<(), StorageError> {
    let invalid = |p: &Path| {
        p.as_os_str().is_empty()
            || p.components().any(|c| matches!(c, std::path::Component::ParentDir))
    };
    if invalid(from) || invalid(to) {
        return Err(StorageError::UnsafeDirectory);
    }
    if from == to || from.starts_with(to) || to.starts_with(from) {
        Err(StorageError::Occupied)
    } else {
        Ok(())
    }
}

impl Selection {
    /// Only reads the discovery snapshot. Probing live paths belongs on the worker.
    pub fn capture(from: &Path, to: &Path) -> Result<Self, StorageError> {
        distinct(from, to)?;
        let from = odin_storage::scanned_library(from)?;
        let to = odin_storage::scanned_library(to)?;
        Self::selected(from, to)
    }

    pub fn selected(from: LibraryId, to: LibraryId) -> Result<Self, StorageError> {
        distinct(from.root(), to.root())?;
        distinct(from.canonical_root(), to.canonical_root())?;
        Ok(Self { from, to })
    }

    pub fn destination(&self) -> &Path {
        self.to.canonical_root()
    }

    pub fn destination_requested(&self) -> &Path {
        self.to.root()
    }

    fn matches_discovery(
        &self,
        lookup: impl Fn(&Path) -> Result<LibraryId, StorageError>,
    ) -> bool {
        [&self.from, &self.to].into_iter().all(|selected| library_matches_discovery(selected, &lookup))
    }

    pub fn available(&self, game: &model::InstalledGame, dest: &Path) -> Result<u64, StorageError> {
        self.check(game, dest, MoveStep::Prepare)
    }

    fn check(
        &self,
        game: &model::InstalledGame,
        dest: &Path,
        step: MoveStep,
    ) -> Result<u64, StorageError> {
        let folder = game
            .install_dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(StorageError::UnsafeDirectory)?;
        if game.install_dir != game.library.join("steamapps/common").join(folder) {
            return Err(StorageError::UnsafeDirectory);
        }
        distinct(&game.library, dest)?;
        let from = odin_storage::recheck(&game.library, Some(&self.from))?;
        let to = odin_storage::recheck(dest, Some(&self.to))?;
        let _source = from.check_game(
            folder,
            if matches!(step, MoveStep::Renamed) {
                GameTarget::Fresh
            } else {
                GameTarget::Existing
            },
        )?;
        let _target = to.check_game(
            folder,
            if matches!(step, MoveStep::Copied | MoveStep::Renamed) {
                GameTarget::Existing
            } else {
                GameTarget::Fresh
            },
        )?;
        // The real walk includes Workshop data and both manifests. Do not
        // require a second copy's worth of space for a same-filesystem rename.
        if let MoveStep::Copy(required) = step {
            to.space().require_peak(Some(required))?;
        }
        Ok(to.space().available)
    }
}

const SOURCE_PREFIX: &str = "Move stopped. The Proton save path for this game already exists in the original library and may hold local saves.";
const TARGET_PREFIX: &str = "Move stopped. The Proton save path for this game already exists in the destination library and may hold local saves.";
const BOTH_PREFIXES: &str = "Move stopped. Both libraries already have a Proton save path for this game. Either may hold local saves. Nothing was merged.";
const PREFIX_UNKNOWN: &str = "Move stopped. Could not verify this game's Proton save paths. Check both library drives and try again.";
const MOVE_CANCELLED: &str = "Operation cancelled.";

fn prefix_exists(apps: &std::fs::File, relative: &str) -> Result<bool, &'static str> {
    use rustix::{fs::{Mode, OFlags, ResolveFlags, openat2}, io::Errno};

    // The library FD is already pinned and locked. Only look up the exact
    // app entry; never read it, follow Wine's links, or cross a nested mount.
    match openat2(
        apps,
        relative,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    ) {
        Ok(_) => Ok(true), // Any entry (including a final symlink) blocks Move.
        Err(Errno::NOENT) => Ok(false),
        // No syscall, aliasing, inaccessible metadata, and split mount
        // are not evidence of an absent prefix.
        Err(_) => Err(PREFIX_UNKNOWN),
    }
}

struct MovePrefixGuard<'a> {
    from: &'a std::fs::File,
    to: &'a std::fs::File,
    relative: String,
    progress: &'a local::manage::Progress,
    copying: std::cell::Cell<bool>,
    late: std::cell::Cell<Option<&'static str>>,
}

impl<'a> MovePrefixGuard<'a> {
    fn new(
        from: &'a std::fs::File, to: &'a std::fs::File, app: model::AppId,
        progress: &'a local::manage::Progress,
    ) -> Result<Self, &'static str> {
        if app == 0 {
            return Err(PREFIX_UNKNOWN);
        }
        Ok(Self {
            from, to, progress, relative: format!("compatdata/{app}"),
            copying: std::cell::Cell::new(false),
            late: std::cell::Cell::new(None),
        })
    }

    fn preflight(&self) -> Result<(), &'static str> {
        match (prefix_exists(self.from, &self.relative)?, prefix_exists(self.to, &self.relative)?) {
            (false, false) => Ok(()),
            (true, false) => Err(SOURCE_PREFIX),
            (false, true) => Err(TARGET_PREFIX),
            (true, true) => Err(BOTH_PREFIXES),
        }
    }

    fn check(&self, step: MoveStep) -> Result<(), String> {
        match step {
            MoveStep::Copy(_) => {
                self.preflight()?;
                self.copying.set(true);
            }
            MoveStep::Prepare if self.copying.get() => {
                if let Err(reason) = self.preflight() {
                    // Copy owns staging at this second Prepare. Returning an
                    // error here would skip the mover's verified cleanup.
                    self.late.set(Some(reason));
                    self.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            MoveStep::Prepare => self.preflight()?,
            // These steps are already published. Keep the mover's existing
            // recovery semantics; no new error after source rename/publication.
            MoveStep::Renamed | MoveStep::Copied => {},
        }
        Ok(())
    }

    fn finish(
        &self, result: Result<local::manage::MoveReport, String>,
    ) -> Result<local::manage::MoveReport, String> {
        match (result, self.late.get()) {
            // Only this exact terminal result means the mover reached its
            // pre-publication cancellation/cleanup path. Preserve real
            // source/pin/volume failures rather than hiding them as a block.
            (Err(error), Some(reason)) if error == MOVE_CANCELLED => Err(reason.into()),
            (result, _) => result,
        }
    }
}

pub(crate) fn run(
    selection: Result<Selection, StorageError>,
    game: &model::InstalledGame,
    dest: &Path,
    progress: &local::manage::Progress,
) -> Result<local::manage::MoveReport, MoveFailure> {
    let selection = selection?;
    // Both locks are nonblocking. Never wait in reverse order for another transfer.
    let _from = crate::download::odin::reserve_library(&selection.from)?;
    let _to = crate::download::odin::reserve_library(&selection.to)?;
    selection.check(game, dest, MoveStep::Prepare)?;
    // Discovery deduplicates app IDs. Check the underlying manifest rows
    // before moving a directory that another application may still need.
    let rows = local::move_owners(&game.library)?;
    let folder = game.install_dir.file_name().ok_or(StorageError::UnsafeDirectory)?;
    if local::move_owners(dest)?.iter().any(|g| g.app_id == game.app_id || g.install_dir.file_name() == Some(folder)) {
        return Err(StorageError::Occupied.into());
    }
    let mut matching = rows.iter().filter(|g| g.install_dir == game.install_dir);
    let first = matching.next().ok_or(StorageError::GameMissing)?;
    if first.app_id != game.app_id || matching.next().is_some() {
        return Err(
            "Multiple manifests refer to this game folder. Check the library before moving.".into(),
        );
    }
    if first.last_updated != game.last_updated || first.size_on_disk != game.size_on_disk || first.state != game.state {
        return Err(StorageError::LibraryChanged.into());
    }
    // Only the selected, locked libraries and the verified manifest owner
    // are in scope. The first check happens before the mover stages anything.
    let prefix = MovePrefixGuard::new(&_from, &_to, game.app_id, progress)?;
    prefix.preflight()?;
    // The existing mover accepts a String callback and immediately
    // propagates a failed check. Carry its typed cause beside that call,
    // without changing the mover or guessing from the returned text.
    let typed = std::cell::Cell::new(None);
    let result = local::manage::move_game_locked(game, dest, progress, &_from, &_to, |step| {
        selection.check(game, dest, step).map_err(|error| {
            typed.set(Some(checked_move_storage_failure(step, error)));
            error.to_string()
        })?;
        prefix.check(step)
    });
    prefix.finish(result).map_err(|message| MoveFailure { storage: typed.get(), message })
}

#[cfg(test)]
#[test]
fn ui_w38_move_failure_preserves_measured_space_and_real_terminal_phases() {
    let ticket = crate::session::ui_w18_move_fixture(41, 3);
    let mut snapshot = MoveSnapshot::read(ticket, &Progress::default());
    assert_eq!(snapshot.phase, MovePhase::Preparing);
    assert_eq!(snapshot.storage_failure(), None);

    let step = MoveStep::Copy(80);
    let space = odin_storage::Space::measured(79, 1).unwrap();
    let error = space.require_peak(Some(80)).unwrap_err();
    let failure = MoveFailure::from(checked_move_storage_failure(step, error));
    snapshot.record_worker_failure(Some(&failure));
    assert_eq!(snapshot.phase, MovePhase::Failed);
    assert_eq!(snapshot.storage_failure(), Some(StorageError::Insufficient { required: 80, available: 79 }));
    assert_eq!(
        checked_move_storage_failure(step, StorageError::Full),
        StorageError::Insufficient { required: 80, available: 0 }
    );
    assert_eq!(
        checked_move_storage_failure(step, StorageError::SpaceUnknown),
        StorageError::SpaceUnknown
    );

    for phase in [MovePhase::Cancelled, MovePhase::CancelledSourceRetained, MovePhase::Completed] {
        let mut original = MoveSnapshot::read(snapshot.ticket.clone(), &Progress::default());
        original.phase = phase;
        original.record_worker_failure(Some(&failure));
        assert_eq!(original.phase, phase);
        assert_eq!(original.storage_failure(), None);
    }
}

#[cfg(test)]
mod move_prefix_tests;

#[cfg(test)]
#[test]
fn identical_library_paths_include_canonical_aliases() {
    assert_eq!(
        distinct(Path::new("sd"), Path::new("sd/")),
        Err(StorageError::Occupied)
    );
    assert_eq!(distinct(Path::new("sd"), Path::new("sd2")), Ok(()));
}

#[cfg(test)]
#[test]
fn overlapping_and_invalid_move_targets_are_rejected() {
    assert_eq!(
        distinct(Path::new("/mnt/sd/Steam"), Path::new("/mnt/sd/Steam/nested")),
        Err(StorageError::Occupied)
    );
    assert_eq!(
        distinct(Path::new("/mnt/sd/Steam/nested"), Path::new("/mnt/sd/Steam")),
        Err(StorageError::Occupied)
    );
    assert_eq!(
        distinct(Path::new(""), Path::new("/mnt/sd/Steam")),
        Err(StorageError::UnsafeDirectory)
    );
    assert_eq!(
        distinct(Path::new("/mnt/sd/../other"), Path::new("/mnt/internal")),
        Err(StorageError::UnsafeDirectory)
    );
    assert_eq!(
        distinct(Path::new("/mnt/internal/Steam"), Path::new("/mnt/sd/Steam")),
        Ok(())
    );
}

#[cfg(test)]
mod move_stop_ticket_tests {
    use super::*;

    fn volume(root: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": root, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": "/fixture",
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }

    #[test]
    fn same_path_remount_on_either_side_or_unknown_volume_rejects_stop() {
        let from = "/fixture/source";
        let to = "/fixture/target";
        let selection = Selection::selected(volume(from, 10), volume(to, 20)).unwrap();
        let observed = |path: &Path, a, b| {
            if path == Path::new(from) { Ok(volume(from, a)) }
            else if path == Path::new(to) { Ok(volume(to, b)) }
            else { Err(StorageError::Unavailable) }
        };
        assert!(selection.matches_discovery(|p| observed(p, 10, 20)));
        assert!(!selection.matches_discovery(|p| observed(p, 11, 20)));
        assert!(!selection.matches_discovery(|p| observed(p, 10, 21)));
        assert!(!selection.matches_discovery(|_| Err(StorageError::Unavailable)));
    }

    #[test]
    fn w53_move_mount_proofs_keep_only_the_independently_scanned_identity() {
        let from = "/fixture/source";
        let to = "/fixture/target";
        let source = model::InstalledGame {
            app_id: 42,
            name: "Fixture".into(),
            install_dir: "/fixture/source/steamapps/common/fixture".into(),
            library: from.into(),
            size_on_disk: 32,
            last_updated: Some(1),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let selection = Selection::selected(volume(from, 10), volume(to, 20)).unwrap();
        let ticket = MoveTicket::new(10, 3, 42, 9, selection, &source);
        let roots: [PathBuf; 2] = [from.into(), to.into()];
        let observe = |roots: &[PathBuf], incomplete: &[PathBuf], a, b: Option<u64>| {
            ticket.observed_mounts_with(roots, incomplete, |path| {
                if path == Path::new(from) {
                    Ok(volume(from, a))
                } else if path == Path::new(to) {
                    b.map(|mount| volume(to, mount)).ok_or(StorageError::Unavailable)
                } else {
                    Err(StorageError::Unavailable)
                }
            })
        };
        assert_eq!(observe(&roots, &[], 10, Some(20)), MoveMountProofs { source: true, destination: true });
        assert_eq!(observe(&roots[..1], &[], 10, Some(20)), MoveMountProofs { source: true, destination: false });
        assert_eq!(observe(&roots, &[], 10, None), MoveMountProofs { source: true, destination: false });
        assert_eq!(observe(&roots, &[], 10, Some(21)), MoveMountProofs { source: true, destination: false });
        assert_eq!(observe(&roots, &[to.into()], 10, Some(20)), MoveMountProofs { source: true, destination: false });
        assert_eq!(observe(&roots, &[], 11, Some(20)), MoveMountProofs { source: false, destination: true });
        assert_eq!(observe(&roots, &[from.into()], 10, Some(20)), MoveMountProofs { source: false, destination: true });
        assert!(ticket.matches_source(&source)); // The manifest is identical across these scans.
    }

    #[test]
    fn move_mount_proof_rejects_incomplete_aliases_on_either_endpoint() {
        // Absolute fixture paths on both hosts. No path here is probed.
        let root = Path::new(if cfg!(windows) { "X:/" } else { "/" });
        let card = root.join("run/media/fixture/Card");
        let from = card.join("SourceAlias");
        let canonical_from = card.join("Source");
        let to = root.join("home/fixture/InternalAlias");
        let canonical_to = root.join("home/fixture/Internal");
        let id = |requested: &Path, canonical: &Path, mount_point: &Path, mount: u64| -> LibraryId {
            serde_json::from_value(serde_json::json!({
                "root": requested, "canonical": canonical, "boot": "fixture-boot",
                "mount": mount, "unique_mount": mount, "mount_point": mount_point,
                "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
            })).unwrap()
        };
        let source_volume = id(&from, &canonical_from, &card, 10);
        let dest_volume = id(&to, &canonical_to, root, 20);
        let source = model::InstalledGame {
            app_id: 42, name: "Fixture".into(),
            install_dir: from.join("steamapps/common/fixture"), library: from.clone(),
            size_on_disk: 32, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let selection = Selection::selected(source_volume.clone(), dest_volume.clone()).unwrap();
        let ticket = MoveTicket::new(10, 3, 42, 9, selection, &source);
        let roots = [from.clone(), canonical_from.clone(), to.clone(), canonical_to.clone()];
        let observe = |incomplete: &[PathBuf], observed_source: Option<LibraryId>| {
            ticket.observed_mounts_with(&roots, incomplete, |path| {
                if path == from { observed_source.clone().ok_or(StorageError::Unavailable) }
                else if path == to { Ok(dest_volume.clone()) }
                else { Err(StorageError::Unavailable) }
            })
        };
        let complete = MoveMountProofs { source: true, destination: true };
        let source_unknown = MoveMountProofs { source: false, destination: true };
        assert_eq!(observe(&[], Some(source_volume.clone())), complete);
        assert_eq!(observe(&[from.clone()], Some(source_volume.clone())), source_unknown);
        assert_eq!(observe(&[canonical_to.clone()], Some(source_volume.clone())),
            MoveMountProofs { source: true, destination: false });
        assert_eq!(observe(&[], None), source_unknown);
        assert_eq!(observe(&[], Some(id(&from, &canonical_to, root, 20))), source_unknown);
        assert_eq!(observe(&[], Some(id(&from, &canonical_from, &card, 11))), source_unknown);
        assert_eq!(observe(&[canonical_from], Some(source_volume.clone())), source_unknown);
        assert_eq!(observe(&[], Some(source_volume)), complete); // Later, complete coherent scan.
    }

    #[test]
    fn volume_available_spaced_sibling_cannot_replace_selected_destination() {
        let root = Path::new(if cfg!(windows) { "X:/" } else { "/" });
        let card = root.join("run/media/player/Portable Card");
        let from = root.join("Home Library");
        let to = card.join("Primary Games");
        let sibling = card.join("Secondary Games");
        let replacement = card.join("Same Label New Device");
        let id = |path: &Path, mount_point: &Path, mount: u64, unique: u64, inode: u64| {
            serde_json::from_value::<LibraryId>(serde_json::json!({
                "root": path, "canonical": path, "boot": "fixture-boot",
                "mount": mount, "unique_mount": unique, "mount_point": mount_point,
                "device": unique, "root_inode": inode, "apps_inode": inode + 1,
                "apps_device": unique
            }))
            .unwrap()
        };
        let internal = id(&from, root, 10, 100, 11);
        let selected = id(&to, &card, 20, 200, 21);
        let other = id(&sibling, &card, 20, 200, 23);
        let new_card = id(&to, &card, 20, 201, 31);
        let new_other = id(&replacement, &card, 20, 201, 33);
        let source = model::InstalledGame {
            app_id: 42,
            name: "Fixture".into(),
            install_dir: from.join("steamapps/common/Game With Spaces"),
            library: from.clone(),
            size_on_disk: 32,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let old = MoveTicket::new(
            10,
            3,
            42,
            9,
            Selection::selected(internal.clone(), selected.clone()).unwrap(),
            &source,
        );
        let observe =
            |ticket: &MoveTicket, visible: &[PathBuf], at_selected: Option<&LibraryId>| {
                ticket.observed_mounts_with(visible, &[], |path| {
                    if path == from {
                        Ok(internal.clone())
                    } else if path == to {
                        at_selected.cloned().ok_or(StorageError::Unavailable)
                    } else if path == sibling {
                        Ok(other.clone())
                    } else if path == replacement {
                        Ok(new_other.clone())
                    } else {
                        Err(StorageError::Unavailable)
                    }
                })
            };
        let present = MoveMountProofs {
            source: true,
            destination: true,
        };
        let absent = MoveMountProofs {
            source: true,
            destination: false,
        };
        let both = [from.clone(), sibling.clone(), to.clone()];
        assert_eq!(observe(&old, &both, Some(&selected)), present);
        // Disappeared from inventory even though the older lookup still knows the path.
        assert_eq!(
            observe(&old, &[from.clone(), sibling.clone()], Some(&selected)),
            absent
        );
        // A second root on that very mount cannot stand in for the selected root.
        assert_eq!(observe(&old, &both, Some(&other)), absent);
        assert_eq!(observe(&old, &[from.clone()], None), absent);

        // Same label, path and legacy mount ID, but a new unique mount/device.
        let replaced = [from.clone(), replacement.clone(), to.clone()];
        assert_eq!(observe(&old, &replaced, Some(&new_card)), absent);
        let reviewed = MoveTicket::new(
            10,
            3,
            42,
            10,
            Selection::selected(internal.clone(), new_card.clone()).unwrap(),
            &source,
        );
        assert_eq!(observe(&reviewed, &replaced, Some(&new_card)), present);
        assert_eq!(observe(&reviewed, &both, Some(&selected)), absent);
    }

    #[test]
    fn w53_move_completion_copy_and_report_keep_exact_requested_destination() {
        let source = model::InstalledGame {
            app_id: 42, name: "Fixture".into(), library: "/fixture/source".into(),
            install_dir: "/fixture/source/steamapps/common/Title".into(),
            size_on_disk: 32, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let ticket = MoveTicket::new(10, 3, 42, 9,
            Selection::selected(volume("/fixture/source",10),volume("/fixture/target",20)).unwrap(), &source);
        let target = model::InstalledGame { library: "/fixture/target".into(),
            install_dir: "/fixture/target/steamapps/common/Title".into(), ..source.clone() };
        let other = model::InstalledGame { library: "/fixture/other".into(),
            install_dir: "/fixture/other/steamapps/common/Title".into(), ..source.clone() };
        let changed = model::InstalledGame { last_updated: Some(2), ..target.clone() };
        let wrong_app = model::InstalledGame { app_id: 43, ..target.clone() };
        assert!(ticket.matches_destination(&target));
        assert!(!ticket.matches_destination(&other) && !ticket.matches_destination(&changed));
        assert!(ticket.scanned_destination(&[target.clone(), other.clone()]).is_some());
        assert!(ticket.scanned_destination(&[target.clone(), target.clone()]).is_none());
        assert!(ticket.scanned_destination(&[target.clone(), wrong_app]).is_none());
        assert!(ticket.scanned_destination(&[changed, other]).is_none());
        let mut report = local::manage::MoveReport { app_id: 42, from_library: source.library.clone(),
            to_library: target.library.clone(), new_install_dir: target.install_dir.clone(),
            bytes_moved: 32, files_moved: 1, workshop_moved: false, used_rename: false };
        assert!(ticket.matches_report(&report));
        report.app_id = 43;
        assert!(!ticket.matches_report(&report));
        report.app_id = 42; report.new_install_dir = source.install_dir.clone();
        assert!(!ticket.matches_report(&report));
        report.new_install_dir = target.install_dir.clone(); report.to_library = "/fixture/elsewhere".into();
        assert!(!ticket.matches_report(&report));
    }

    #[test]
    fn w53_move_cancel_and_same_app_remount_retry_keep_independent_disk_receipts() {
        use crate::{Event, State, state::Phase};
        use std::sync::atomic::Ordering;

        let from = "/fixture/source";
        let to = "/fixture/target";
        let source = model::InstalledGame {
            app_id: 42,
            name: "Fixture".into(),
            install_dir: "/fixture/source/steamapps/common/fixture".into(),
            library: from.into(),
            size_on_disk: 32,
            last_updated: Some(1),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let ticket = |job, mount| {
            let selection = Selection::selected(volume(from, 10), volume(to, mount)).unwrap();
            MoveTicket::new(10, 3, source.app_id, job, selection, &source)
        };
        let old = ticket(9, 20);
        let retry = ticket(10, 21); // Identical pathname, different target volume and job.
        let roots = [PathBuf::from(from), PathBuf::from(to)];
        let observed = |path: &Path| {
            if path == Path::new(from) {
                Ok(volume(from, 10))
            } else if path == Path::new(to) {
                Ok(volume(to, 21))
            } else {
                Err(StorageError::Unavailable)
            }
        };
        let mut state = State::default();
        state.phase = Phase::LoggedIn;
        state.steam_id = 10;
        state.launch_epoch = 3;
        let prior = Progress::default();
        prior.total_bytes.store(80, Ordering::Relaxed);
        state.apply(&Event::MoveAccepted(MoveSnapshot::read(old.clone(), &prior)));

        // Inject copy counters and a terminal event without a filesystem worker.
        prior.done_bytes.store(30, Ordering::Relaxed);
        assert!(prior.request_move_cancel());
        let stopping = MoveSnapshot::read(old.clone(), &prior);
        assert_eq!(stopping.phase, MovePhase::StopRequested);
        state.apply(&Event::MoveProgressScoped(stopping.clone()));
        let pending = state.move_status(source.app_id).unwrap();
        assert_eq!((pending.done_bytes, pending.total_bytes - pending.done_bytes), (30, 50));
        assert!(state.moving.contains_key(&source.app_id));

        let cancelled = MoveSnapshot { phase: MovePhase::Cancelled, ..stopping.clone() };
        let deliver_cancelled = |state: &mut State| state.apply(&Event::MoveTerminal {
            snapshot: cancelled.clone(),
            result: Err("fixture cancelled".into()),
        });
        deliver_cancelled(&mut state);
        assert_eq!(state.move_status(source.app_id), Some(&cancelled));
        assert!(!state.moving.contains_key(&source.app_id));
        assert_eq!(old.observed_mounts_with(&roots, &[], observed), MoveMountProofs { source: true, destination: false });

        let next = Progress::default();
        next.total_bytes.store(90, Ordering::Relaxed);
        let accepted = MoveSnapshot::read(retry.clone(), &next);
        state.apply(&Event::MoveAccepted(accepted.clone()));
        state.apply(&Event::MoveProgressScoped(stopping)); // Queued before cancellation.
        deliver_cancelled(&mut state); // Late duplicate for the replaced target.
        let actual = state.move_status(source.app_id).unwrap();
        assert_eq!(actual, &accepted);
        assert_eq!(actual.phase, MovePhase::Preparing);
        assert_eq!((actual.done_bytes, actual.total_bytes - actual.done_bytes), (0, 90));
        assert_eq!(actual.ticket.observed_mounts_with(&roots, &[], observed), MoveMountProofs { source: true, destination: true });
        assert!(state.moving.contains_key(&source.app_id));
    }

    #[test]
    fn replacement_job_relogin_and_changed_source_are_not_the_reviewed_ticket() {
        let from = "/fixture/source";
        let to = "/fixture/target";
        let mut source = model::InstalledGame {
            app_id: 42,
            name: "Fixture".into(),
            install_dir: "/fixture/source/steamapps/common/fixture".into(),
            library: from.into(),
            size_on_disk: 32,
            last_updated: Some(1),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let selection = Selection::selected(volume(from, 10), volume(to, 20)).unwrap();
        let ticket = MoveTicket::new(10, 3, 42, 9, selection.clone(), &source);
        assert!(ticket.matches_session(10, 3));
        assert!(!ticket.matches_session(10, 4));
        assert!(!ticket.matches_session(11, 3));
        assert!(ticket.matches_source(&source));
        assert_ne!(MoveTicket::new(10, 3, 42, 10, selection, &source), ticket);
        source.last_updated = Some(2);
        assert!(!ticket.matches_source(&source));
    }
}

#[cfg(test)]
mod m48y_storage_selection_tests {
    use super::*;

    fn library(root: &Path, canonical: &Path, point: &Path, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": canonical, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": point,
            "device": 17, "root_inode": mount + 1, "apps_inode": mount + 2,
            "apps_device": 17
        }))
        .unwrap()
    }

    #[test]
    fn reviewed_library_paths_reject_duplicate_and_nested_requested_aliases() {
        let base = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("fixture");
        let source_mount = base.join("first");
        let target_mount = base.join("second");
        let requested = base.join("Library");
        let source = library(&requested, &source_mount.join("Steam"), &source_mount, 10);

        // A display path cannot be both endpoints, even when two observations
        // captured different canonical volumes or a child alias.
        for alias in [requested.clone(), requested.join("Child")] {
            let target = library(&alias, &target_mount.join("Steam"), &target_mount, 20);
            assert_eq!(Selection::selected(source.clone(), target.clone()), Err(StorageError::Occupied));
            assert_eq!(Selection::selected(target, source.clone()), Err(StorageError::Occupied));
        }

        let other = base.join("LibraryOther"); // Same text prefix, not the same path.
        let canonical_alias = library(&other, source.canonical_root(), &source_mount, 10);
        assert_eq!(Selection::selected(source.clone(), canonical_alias), Err(StorageError::Occupied));

        for (point, mount) in [(&source_mount, 10), (&target_mount, 20)] {
            let canonical = point.join("SteamOther");
            let selection = Selection::selected(source.clone(), library(&other, &canonical, point, mount)).unwrap();
            assert_eq!(selection.destination_requested(), other);
            assert_eq!(selection.destination(), canonical);
        }
    }

    #[test]
    fn terminal_capacity_keeps_unknown_distinct_from_measured_zero_across_steps() {
        use std::sync::atomic::Ordering;

        let base = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join("fixture");
        let from = base.join("from");
        let to = base.join("to");
        let source = model::InstalledGame {
            app_id: 42, name: "Fixture".into(),
            install_dir: from.join("steamapps/common/fixture"), library: from.clone(),
            size_on_disk: 80, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let selection = Selection::selected(library(&from, &from, &from, 10), library(&to, &to, &to, 20)).unwrap();
        let old = MoveTicket::new(10, 3, 42, 9, selection.clone(), &source);
        let retry = MoveTicket::new(10, 3, 42, 10, selection, &source);
        let progress = Progress::default();
        progress.done_bytes.store(0, Ordering::Relaxed);
        progress.total_bytes.store(80, Ordering::Relaxed);

        let unknown = odin_storage::Space::measured(0, 0).unwrap_err();
        let zero = odin_storage::Space::measured(0, 4096).unwrap().require_peak(Some(80)).unwrap_err();
        let shortage = odin_storage::Space::measured(79, 4096).unwrap().require_peak(Some(80)).unwrap_err();
        let observed = |ticket, step, reason| {
            MoveSnapshot::terminal(
                ticket,
                &progress,
                Some(&MoveFailure::from(checked_move_storage_failure(step, reason))),
            )
        };
        let failed = observed(old.clone(), MoveStep::Copy(80), unknown);
        assert_eq!((failed.phase, failed.storage_failure()), (MovePhase::Failed, Some(StorageError::SpaceUnknown)));
        for step in [MoveStep::Prepare, MoveStep::Copy(0), MoveStep::Renamed, MoveStep::Copied] {
            assert_eq!(observed(retry.clone(), step, zero).storage_failure(), Some(StorageError::Full));
        }
        let measured = observed(retry.clone(), MoveStep::Copy(80), zero);
        assert_eq!(measured.storage_failure(), Some(StorageError::Insufficient { required: 80, available: 0 }));
        assert_eq!(observed(retry.clone(), MoveStep::Copy(80), shortage).storage_failure(),
            Some(StorageError::Insufficient { required: 80, available: 79 }));
        assert_eq!((measured.ticket.job(), measured.done_bytes, measured.total_bytes), (10, 0, 80));
        assert_eq!((failed.ticket.job(), failed.storage_failure()), (9, Some(StorageError::SpaceUnknown)));
        assert_eq!(MoveSnapshot::terminal(retry, &progress, None).storage_failure(), None);
    }
}
