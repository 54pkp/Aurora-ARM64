//! Snapshot a move at selection time. Never substitute another mount while waiting.
use local::manage::MoveStep;
use local::odin_storage::{self, GameTarget, LibraryId, StorageError};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    from: LibraryId,
    to: LibraryId,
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
        distinct(from.canonical_root(), to.canonical_root())?;
        Ok(Self { from, to })
    }

    pub fn destination(&self) -> &Path {
        self.to.canonical_root()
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

pub(crate) fn run(
    selection: Result<Selection, StorageError>,
    game: &model::InstalledGame,
    dest: &Path,
    progress: &local::manage::Progress,
) -> Result<local::manage::MoveReport, String> {
    let selection = selection.map_err(|e| e.to_string())?;
    let check = |step| {
        selection
            .check(game, dest, step)
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    // Both locks are nonblocking. Never wait in reverse order for another transfer.
    let _from = crate::download::odin::reserve_library(&selection.from).map_err(|e| e.to_string())?;
    let _to = crate::download::odin::reserve_library(&selection.to).map_err(|e| e.to_string())?;
    check(MoveStep::Prepare)?;
    // Discovery deduplicates app IDs. Check the underlying manifest rows
    // before moving a directory that another application may still need.
    let rows = local::move_owners(&game.library)?;
    let folder = game.install_dir.file_name().ok_or_else(|| StorageError::UnsafeDirectory.to_string())?;
    if local::move_owners(dest)?.iter().any(|g| g.app_id == game.app_id || g.install_dir.file_name() == Some(folder)) {
        return Err(StorageError::Occupied.to_string());
    }
    let mut matching = rows.iter().filter(|g| g.install_dir == game.install_dir);
    let first = matching
        .next()
        .ok_or_else(|| StorageError::GameMissing.to_string())?;
    if first.app_id != game.app_id || matching.next().is_some() {
        return Err(
            "Multiple manifests refer to this game folder. Check the library before moving.".into(),
        );
    }
    if first.last_updated != game.last_updated || first.size_on_disk != game.size_on_disk || first.state != game.state {
        return Err(StorageError::LibraryChanged.to_string());
    }
    local::manage::move_game_locked(game, dest, progress, &_from, &_to, check)
}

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
