//! Per-library storage category breakdown and move-game preflight guard.
//!
//! Read-only filesystem inspection: never mutates library directories, never
//! follows symlinks or Windows reparse points (important for Proton
//! `compatdata/*/pfx/dosdevices` links), and never substitutes a parent
//! filesystem when a library path is unmounted.

use model::{AppId, InstalledGame};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum directory nesting depth when summing library storage categories.
/// Guards against pathological or synthetic directory loops on platforms without
/// `(dev, ino)` cycle detection.
const MAX_DIR_WALK_DEPTH: usize = 64;

/// Default extra free-space headroom required when moving a game (256 MiB).
pub const DEFAULT_MOVE_SAFETY_MARGIN_BYTES: u64 = 256 * 1024 * 1024;

/// Storage usage breakdown for a single Steam library folder.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LibraryStorageBreakdown {
    pub library: PathBuf,
    /// Bytes under `<library>/steamapps/common`.
    pub games_bytes: u64,
    /// Bytes under `<library>/steamapps/music`.
    pub soundtracks_bytes: u64,
    /// Bytes under `<library>/steamapps/shadercache`.
    pub shader_cache_bytes: u64,
    /// Bytes under `<library>/steamapps/compatdata`.
    pub compat_prefixes_bytes: u64,
    /// Available bytes on the filesystem backing `<library>`, or `None` if unmounted/unavailable.
    pub free_space_bytes: Option<u64>,
}

impl LibraryStorageBreakdown {
    /// Sum of all accounted Steam content categories in this library.
    pub fn used_bytes(&self) -> u64 {
        self.games_bytes
            .saturating_add(self.soundtracks_bytes)
            .saturating_add(self.shader_cache_bytes)
            .saturating_add(self.compat_prefixes_bytes)
    }

    /// Accounted Steam content plus available free space on the library volume.
    pub fn total_accounted_bytes(&self) -> u64 {
        self.used_bytes().saturating_add(self.free_space_bytes.unwrap_or(0))
    }

    /// Fraction of `total_accounted_bytes()` occupied by `bytes`, in `0.0..=1.0`.
    pub fn category_fraction(&self, bytes: u64) -> f32 {
        let total = self.total_accounted_bytes();
        if total == 0 {
            0.0
        } else {
            (bytes as f64 / total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// Compute the per-category storage breakdown for one Steam library root.
///
/// Missing category folders count as `0` bytes. Symlinks and Windows reparse
/// points are never followed, including at `<library>` or `<library>/steamapps`.
pub fn library_storage_breakdown(library: &Path) -> LibraryStorageBreakdown {
    let steamapps = library.join("steamapps");
    let (games_bytes, soundtracks_bytes, shader_cache_bytes, compat_prefixes_bytes) =
        if is_real_dir(library) && is_real_dir(&steamapps) {
            (
                dir_size_no_symlinks(&steamapps.join("common")),
                dir_size_no_symlinks(&steamapps.join("music")),
                dir_size_no_symlinks(&steamapps.join("shadercache")),
                dir_size_no_symlinks(&steamapps.join("compatdata")),
            )
        } else {
            (0, 0, 0, 0)
        };
    let free_space_bytes = free_space_for_library(library);

    LibraryStorageBreakdown {
        library: library.to_path_buf(),
        games_bytes,
        soundtracks_bytes,
        shader_cache_bytes,
        compat_prefixes_bytes,
        free_space_bytes,
    }
}

/// Compute storage breakdowns for a list of Steam libraries in order.
pub fn libraries_storage_breakdown(libraries: &[PathBuf]) -> Vec<LibraryStorageBreakdown> {
    libraries.iter().map(|lib| library_storage_breakdown(lib)).collect()
}

/// Real per-game auxiliary storage footprint inside a Steam library
/// (`shadercache/<app_id>`, `compatdata/<app_id>`, `workshop/content/<app_id>`).
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PerGameStorageBreakdown {
    pub app_id: AppId,
    pub shader_cache_bytes: u64,
    pub compatdata_bytes: u64,
    pub workshop_bytes: u64,
}

/// Orphaned `shadercache/<app_id>` and `compatdata/<app_id>` directories whose
/// `app_id` is no longer present in the library's installed games list.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrphanedStorageSummary {
    pub orphaned_shader_apps: Vec<AppId>,
    pub orphaned_shader_bytes: u64,
    pub orphaned_compat_apps: Vec<AppId>,
    pub orphaned_compat_bytes: u64,
}

impl OrphanedStorageSummary {
    /// Total bytes occupied by orphaned shader caches and Proton compatdata prefixes.
    pub fn total_bytes(&self) -> u64 {
        self.orphaned_shader_bytes
            .saturating_add(self.orphaned_compat_bytes)
    }

    /// Total count of distinct orphaned directories across shadercache and compatdata.
    pub fn total_dirs(&self) -> usize {
        self.orphaned_shader_apps.len() + self.orphaned_compat_apps.len()
    }
}

/// Combined library breakdown + per-game shader/compatdata/workshop sizes + orphaned dirs.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LibraryDetailedStorage {
    pub breakdown: LibraryStorageBreakdown,
    pub per_game: std::collections::BTreeMap<AppId, PerGameStorageBreakdown>,
    pub orphaned: OrphanedStorageSummary,
}

/// Inspect `<library>/steamapps/{shadercache,compatdata,workshop/content}/<app_id>`
/// read-only without following symlinks, returning real per-game sizes and orphaned
/// cache/compatdata totals for apps not in `installed_app_ids`.
pub fn library_detailed_storage(
    library: &Path,
    installed_app_ids: &[AppId],
) -> LibraryDetailedStorage {
    let breakdown = library_storage_breakdown(library);
    let mut per_game: std::collections::BTreeMap<AppId, PerGameStorageBreakdown> =
        std::collections::BTreeMap::new();
    let mut orphaned = OrphanedStorageSummary::default();

    let steamapps = library.join("steamapps");
    if !is_real_dir(library) || !is_real_dir(&steamapps) {
        return LibraryDetailedStorage {
            breakdown,
            per_game,
            orphaned,
        };
    }

    let installed_set: std::collections::HashSet<AppId> =
        installed_app_ids.iter().copied().collect();

    let scan_numeric_subdirs = |parent: &Path| -> Vec<(AppId, u64)> {
        if !is_real_dir(parent) {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(parent) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type()
                && ft.is_symlink()
            {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Ok(app_id) = name_str.parse::<AppId>() else {
                continue;
            };
            if app_id == 0 {
                continue;
            }
            let bytes = dir_size_no_symlinks(&entry.path());
            if bytes > 0 {
                out.push((app_id, bytes));
            }
        }
        out.sort_by_key(|(id, _)| *id);
        out
    };

    for (app_id, bytes) in scan_numeric_subdirs(&steamapps.join("shadercache")) {
        if installed_set.contains(&app_id) {
            let entry = per_game.entry(app_id).or_insert(PerGameStorageBreakdown {
                app_id,
                ..Default::default()
            });
            entry.shader_cache_bytes = entry.shader_cache_bytes.saturating_add(bytes);
        } else {
            orphaned.orphaned_shader_apps.push(app_id);
            orphaned.orphaned_shader_bytes = orphaned.orphaned_shader_bytes.saturating_add(bytes);
        }
    }

    for (app_id, bytes) in scan_numeric_subdirs(&steamapps.join("compatdata")) {
        if installed_set.contains(&app_id) {
            let entry = per_game.entry(app_id).or_insert(PerGameStorageBreakdown {
                app_id,
                ..Default::default()
            });
            entry.compatdata_bytes = entry.compatdata_bytes.saturating_add(bytes);
        } else {
            orphaned.orphaned_compat_apps.push(app_id);
            orphaned.orphaned_compat_bytes = orphaned.orphaned_compat_bytes.saturating_add(bytes);
        }
    }

    // Checking only the final "content" directory would traverse a redirected workshop parent.
    let workshop = steamapps.join("workshop");
    let workshop_entries = if is_real_dir(&workshop) {
        scan_numeric_subdirs(&workshop.join("content"))
    } else {
        Vec::new()
    };
    for (app_id, bytes) in workshop_entries {
        if installed_set.contains(&app_id) {
            let entry = per_game.entry(app_id).or_insert(PerGameStorageBreakdown {
                app_id,
                ..Default::default()
            });
            entry.workshop_bytes = entry.workshop_bytes.saturating_add(bytes);
        }
    }

    LibraryDetailedStorage {
        breakdown,
        per_game,
        orphaned,
    }
}

/// Recursively sum regular file sizes under `root` without following symlinks
/// or Windows reparse points, and with cycle/depth guards so symlink loops or
/// bind-mount cycles can never recurse infinitely.
pub fn dir_size_no_symlinks(root: &Path) -> u64 {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return 0;
    };
    if crate::is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return 0;
    }

    #[cfg(unix)]
    let mut visited_dirs: HashSet<(u64, u64)> = {
        use std::os::unix::fs::MetadataExt;
        let mut set = HashSet::new();
        set.insert((root_meta.dev(), root_meta.ino()));
        set
    };

    let mut total: u64 = 0;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // Fast pass: skip obvious symlinks from directory entry type without an extra lstat.
            if let Ok(ft) = entry.file_type() {
                if ft.is_symlink() {
                    continue;
                }
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() && depth < MAX_DIR_WALK_DEPTH {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if !visited_dirs.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                }
                stack.push((path, depth + 1));
            }
        }
    }
    total
}

/// Query free space for `library` without walking up to a parent filesystem.
fn free_space_for_library(library: &Path) -> Option<u64> {
    if !is_real_dir(library) {
        return None;
    }
    let steamapps = library.join("steamapps");
    // An empty mountpoint left after removing an SD card is not that card.
    // Never present the capacity of the underlying filesystem as library space.
    if !is_real_dir(&steamapps) { return None; }
    fs4::available_space(&steamapps).ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !crate::is_symlink_or_reparse(&m) && m.is_dir())
}

/// Snapshot of a destination library's mount, writability, and free-space state.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct TargetLibraryProbe {
    pub mounted: bool,
    pub writable: bool,
    pub free_space_bytes: Option<u64>,
}

/// Inspect a destination library on disk without mutating any files.
pub fn probe_target_library(target_library: &Path) -> TargetLibraryProbe {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::odin_storage::{StorageError, preview};
        match preview(target_library, None) {
            Ok((_, space)) => TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(space.available),
            },
            Err(StorageError::ReadOnly | StorageError::PermissionDenied) => TargetLibraryProbe {
                mounted: true,
                writable: false,
                free_space_bytes: free_space_for_library(target_library),
            },
            Err(StorageError::SpaceUnknown) => TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: None,
            },
            Err(StorageError::Full) => TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(0),
            },
            Err(_) => TargetLibraryProbe {
                mounted: false,
                writable: false,
                free_space_bytes: None,
            },
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let steamapps = target_library.join("steamapps");
        if !is_real_dir(target_library) || !is_real_dir(&steamapps) {
            return TargetLibraryProbe {
                mounted: false,
                writable: false,
                free_space_bytes: None,
            };
        }
        let writable = fs::metadata(&steamapps).is_ok_and(|m| !m.permissions().readonly())
            && fs::metadata(target_library).is_ok_and(|m| !m.permissions().readonly());
        let free_space_bytes = fs4::available_space(&steamapps).ok();
        TargetLibraryProbe {
            mounted: true,
            writable,
            free_space_bytes,
        }
    }
}

/// Structured reasons why a move-game operation must be blocked before starting.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum MovePreflightError {
    #[error("cannot move app {app_id} while it is currently running")]
    GameRunning { app_id: AppId },
    #[error("source and destination libraries are the same ({})", .0.display())]
    SameLibrary(PathBuf),
    #[error("destination library is not mounted or missing steamapps ({})", .0.display())]
    TargetUnmounted(PathBuf),
    #[error("destination library is read-only or not writable ({})", .0.display())]
    TargetReadOnly(PathBuf),
    #[error("source library is not available ({})", .0.display())]
    SourceUnavailable(PathBuf),
    #[error("source library is read-only; the original installation cannot be retired ({})", .0.display())]
    SourceReadOnly(PathBuf),
    #[error("Proton save data exists in library {}; moving it separately is not safe", .0.display())]
    ProtectedPrefix(PathBuf),
    #[error("cannot verify the Proton save path in library {}", .0.display())]
    UnverifiedPrefix(PathBuf),
    #[error("cannot determine available space on destination library ({})", .0.display())]
    FreeSpaceUnknown(PathBuf),
    #[error("required move size overflowed (game {game_bytes} + margin {margin_bytes})")]
    SizeOverflow { game_bytes: u64, margin_bytes: u64 },
    #[error(
        "insufficient free space on destination: need {required_bytes} bytes \
         (including {margin_bytes} bytes safety margin), only {available_bytes} bytes available"
    )]
    InsufficientSpace {
        required_bytes: u64,
        margin_bytes: u64,
        available_bytes: u64,
    },
}

/// Approved preflight summary for moving a game to another library.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MovePreflightReport {
    pub app_id: AppId,
    pub source_library: PathBuf,
    pub target_library: PathBuf,
    pub game_bytes: u64,
    pub margin_bytes: u64,
    pub required_bytes: u64,
    pub available_bytes: u64,
}

/// Validate that `game` can safely be moved to `target_library`.
///
/// Blocks the move when:
/// - `game.app_id` is present in `running_apps`,
/// - `target_library` resolves to the same library as `game.library`,
/// - `target_library` is unmounted (or missing `steamapps/`),
/// - `target_library` is read-only / not writable, or
/// - available free space on `target_library` is less than
///   `required_bytes + safety_margin_bytes` (defaulting to 256 MiB).
pub fn preflight_move_game(
    game: &InstalledGame,
    target_library: &Path,
    running_apps: &[AppId],
    safety_margin_bytes: Option<u64>,
) -> Result<MovePreflightReport, MovePreflightError> {
    preflight_move_game_at_selection(game, target_library, running_apps, safety_margin_bytes, None)
}

/// The optional reserve is valid only for a verified same-mount selection. It
/// covers metadata, not another full copy. The locked mover rechecks its actual
/// staging peak if a rename is unavailable. Never use this to select a drive.
pub fn preflight_move_game_at_selection(
    game: &InstalledGame, target_library: &Path, running_apps: &[AppId],
    safety_margin_bytes: Option<u64>, rename_reserve: Option<u64>,
) -> Result<MovePreflightReport, MovePreflightError> {
    let probe = probe_target_library(target_library);
    let margin = safety_margin_bytes.unwrap_or(DEFAULT_MOVE_SAFETY_MARGIN_BYTES);
    let report = preflight_requirement(game, target_library, running_apps, margin, probe, rename_reserve)?;
    check_move_source(&game.library, probe_target_library(&game.library))?;
    check_move_prefixes(game, target_library)?;
    Ok(report)
}

fn check_move_source(root: &Path, probe: TargetLibraryProbe) -> Result<(), MovePreflightError> {
    if !probe.mounted { return Err(MovePreflightError::SourceUnavailable(root.to_owned())); }
    if !probe.writable { return Err(MovePreflightError::SourceReadOnly(root.to_owned())); }
    Ok(())
}

fn check_move_prefixes(game: &InstalledGame, target_library: &Path) -> Result<(), MovePreflightError> {
    check_move_prefix(&game.library, game.app_id)?;
    check_move_prefix(target_library, game.app_id)
}

// Preview only: never create, open, traverse or relocate a prefix. The actual
// Odin move transaction repeats its exact-app check on pinned, locked handles.
fn check_move_prefix(library: &Path, app: AppId) -> Result<(), MovePreflightError> {
    let unknown = || MovePreflightError::UnverifiedPrefix(library.to_owned());
    let apps = library.join("steamapps");
    if app == 0 || !is_real_dir(library) || !is_real_dir(&apps) {
        return Err(unknown());
    }
    let parent = apps.join("compatdata");
    match fs::symlink_metadata(&parent) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(m) if m.is_dir() && !crate::is_symlink_or_reparse(&m) => {}
        _ => return Err(unknown()),
    }
    match fs::symlink_metadata(parent.join(app.to_string())) {
        Ok(_) => Err(MovePreflightError::ProtectedPrefix(library.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(unknown()),
    }
}

/// Deterministic core of [`preflight_move_game`] taking an explicit [`TargetLibraryProbe`].
pub fn preflight_move_game_with_probe(
    game: &InstalledGame,
    target_library: &Path,
    running_apps: &[AppId],
    safety_margin_bytes: u64,
    probe: TargetLibraryProbe,
) -> Result<MovePreflightReport, MovePreflightError> {
    preflight_requirement(game, target_library, running_apps, safety_margin_bytes, probe, None)
}

fn preflight_requirement(
    game: &InstalledGame, target_library: &Path, running_apps: &[AppId], safety_margin_bytes: u64,
    probe: TargetLibraryProbe, rename_reserve: Option<u64>,
) -> Result<MovePreflightReport, MovePreflightError> {
    if running_apps.contains(&game.app_id) {
        return Err(MovePreflightError::GameRunning { app_id: game.app_id });
    }

    if crate::same_library_path(&game.library, target_library) {
        return Err(MovePreflightError::SameLibrary(target_library.to_path_buf()));
    }

    if !probe.mounted {
        return Err(MovePreflightError::TargetUnmounted(target_library.to_path_buf()));
    }

    if !probe.writable {
        return Err(MovePreflightError::TargetReadOnly(target_library.to_path_buf()));
    }

    let available_bytes = probe
        .free_space_bytes
        .ok_or_else(|| MovePreflightError::FreeSpaceUnknown(target_library.to_path_buf()))?;

    let game_bytes = if game.size_on_disk > 0 || rename_reserve.is_some() {
        game.size_on_disk
    } else {
        dir_size_no_symlinks(&game.install_dir)
    };

    let required_bytes = rename_reserve.or_else(|| game_bytes.checked_add(safety_margin_bytes)).ok_or(
        MovePreflightError::SizeOverflow {
            game_bytes,
            margin_bytes: safety_margin_bytes,
        },
    )?;

    let safety_margin_bytes = rename_reserve.unwrap_or(safety_margin_bytes);
    if available_bytes == 0 || available_bytes < required_bytes {
        return Err(MovePreflightError::InsufficientSpace {
            required_bytes,
            margin_bytes: safety_margin_bytes,
            available_bytes,
        });
    }

    Ok(MovePreflightReport {
        app_id: game.app_id,
        source_library: game.library.clone(),
        target_library: target_library.to_path_buf(),
        game_bytes,
        margin_bytes: safety_margin_bytes,
        required_bytes,
        available_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::InstallState;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aurora-storage-breakdown-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_bytes(path: &Path, len: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, vec![0xAB; len]).expect("write test bytes");
    }

    fn sample_game(library: &Path, app_id: AppId, size_on_disk: u64) -> InstalledGame {
        InstalledGame {
            app_id,
            name: format!("Test Game {app_id}"),
            install_dir: library.join("steamapps").join("common").join("TestGame"),
            library: library.to_path_buf(),
            size_on_disk,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn wave3_prefix_preview_refuses_both_directions_and_never_touches_saves() {
        let tmp = TempDir::new("w3-prefix");
        let src = tmp.path().join("NVMe");
        let dst = tmp.path().join("SD");
        for lib in [&src, &dst] { fs::create_dir_all(lib.join("steamapps")).unwrap(); }
        let game = sample_game(&src, 7, 16);
        let review = || check_move_prefixes(&game, &dst);
        assert!(review().is_ok());
        let src_save = src.join("steamapps/compatdata/7/pfx/slot.sav");
        let dst_save = dst.join("steamapps/compatdata/7/pfx/slot.sav");
        write_bytes(&dst_save, 13);
        assert_eq!(review().unwrap_err(), MovePreflightError::ProtectedPrefix(dst.clone()));
        write_bytes(&src_save, 11);
        assert_eq!(review().unwrap_err(), MovePreflightError::ProtectedPrefix(src.clone()));
        assert_eq!(fs::read(src_save).unwrap(), vec![0xab; 11]);
        assert_eq!(fs::read(dst_save).unwrap(), vec![0xab; 13]);
        assert!(check_move_prefix(&src, 8).is_ok());
    }

    #[test]
    fn wave3_prefix_unknown_and_missing_mountpoint_do_not_look_ready() {
        let tmp = TempDir::new("w3-probe");
        let lib = tmp.path();
        assert_eq!(free_space_for_library(lib), None);
        assert!(matches!(check_move_prefix(lib, 91), Err(MovePreflightError::UnverifiedPrefix(_))));
        let lost = TargetLibraryProbe { mounted: false, writable: false, free_space_bytes: None };
        assert!(matches!(check_move_source(lib, lost), Err(MovePreflightError::SourceUnavailable(_))));
        assert!(matches!(check_move_source(lib, TargetLibraryProbe { mounted: true, ..lost }),
            Err(MovePreflightError::SourceReadOnly(_))));
        fs::create_dir_all(lib.join("steamapps")).unwrap();
        fs::write(lib.join("steamapps/compatdata"), b"not a directory").unwrap();
        assert!(matches!(check_move_prefix(lib, 91), Err(MovePreflightError::UnverifiedPrefix(_))));
    }

    #[test]
    fn wave3_known_same_mount_reserves_only_metadata_but_still_needs_writable_space() {
        let tmp = TempDir::new("w3-same-mount");
        let game = sample_game(&tmp.path().join("from"), 7, 1 << 30);
        let to = tmp.path().join("to");
        let run = |writable, free, reserve| preflight_requirement(&game, &to, &[], 256,
            TargetLibraryProbe { mounted: true, writable, free_space_bytes: free }, reserve);
        assert_eq!(run(true, Some(32), Some(32)).unwrap().required_bytes, 32);
        assert!(matches!(run(true, Some(31), Some(32)), Err(MovePreflightError::InsufficientSpace { .. })));
        assert!(matches!(run(true, Some(32), None), Err(MovePreflightError::InsufficientSpace { .. })));
        assert!(matches!(run(false, Some(32), Some(32)), Err(MovePreflightError::TargetReadOnly(_))));
        assert!(matches!(run(true, None, Some(32)), Err(MovePreflightError::FreeSpaceUnknown(_))));
    }

    #[test]
    fn storage_breakdown_counts_each_category_independently() {
        let tmp = TempDir::new("categories");
        let lib = tmp.path().join("LibA");
        let apps = lib.join("steamapps");

        write_bytes(&apps.join("common/GameA/bin/game.exe"), 1024);
        write_bytes(&apps.join("common/GameB/data.pak"), 2048);
        write_bytes(&apps.join("music/OST/01_theme.flac"), 512);
        write_bytes(&apps.join("shadercache/1234/fossilize.foz"), 256);
        write_bytes(&apps.join("compatdata/1234/pfx/user.reg"), 128);
        // Uncategorized files (e.g. manifests) should not inflate category totals.
        write_bytes(&apps.join("appmanifest_1234.acf"), 999);

        let b = library_storage_breakdown(&lib);
        assert_eq!(b.library, lib);
        assert_eq!(b.games_bytes, 3072);
        assert_eq!(b.soundtracks_bytes, 512);
        assert_eq!(b.shader_cache_bytes, 256);
        assert_eq!(b.compat_prefixes_bytes, 128);
        assert_eq!(b.used_bytes(), 3072 + 512 + 256 + 128);
        assert!(b.free_space_bytes.is_some());
        assert!(b.category_fraction(b.games_bytes) >= 0.0);
        assert!(b.category_fraction(b.games_bytes) <= 1.0);
    }

    #[test]
    fn storage_breakdown_missing_library_has_zeroes_and_no_free_space() {
        let tmp = TempDir::new("missing");
        let missing = tmp.path().join("UnmountedDrive");

        let b = library_storage_breakdown(&missing);
        assert_eq!(b.games_bytes, 0);
        assert_eq!(b.soundtracks_bytes, 0);
        assert_eq!(b.shader_cache_bytes, 0);
        assert_eq!(b.compat_prefixes_bytes, 0);
        assert_eq!(b.used_bytes(), 0);
        assert_eq!(b.free_space_bytes, None);
        assert_eq!(b.category_fraction(0), 0.0);
    }

    #[test]
    fn preflight_blocks_running_game() {
        let tmp = TempDir::new("running");
        let src = tmp.path().join("SrcLib");
        let dst = tmp.path().join("DstLib");
        let game = sample_game(&src, 420, 100 * 1024 * 1024);

        let err = preflight_move_game_with_probe(
            &game,
            &dst,
            &[100, 420, 999],
            DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(10 * 1024 * 1024 * 1024),
            },
        )
        .unwrap_err();

        assert_eq!(err, MovePreflightError::GameRunning { app_id: 420 });
    }

    #[test]
    fn preflight_blocks_same_library() {
        let tmp = TempDir::new("same-lib");
        let src = tmp.path().join("LibSame");
        fs::create_dir_all(src.join("steamapps")).expect("create steamapps");
        let game = sample_game(&src, 500, 1024);

        let err = preflight_move_game_with_probe(
            &game,
            &src,
            &[],
            DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(10 * 1024 * 1024 * 1024),
            },
        )
        .unwrap_err();

        assert_eq!(err, MovePreflightError::SameLibrary(src));
    }

    #[test]
    fn preflight_blocks_unmounted_and_read_only_targets() {
        let tmp = TempDir::new("mount-ro");
        let src = tmp.path().join("SrcLib");
        let dst = tmp.path().join("DstLib");
        let game = sample_game(&src, 600, 1024);

        let unmounted = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
            TargetLibraryProbe {
                mounted: false,
                writable: false,
                free_space_bytes: None,
            },
        )
        .unwrap_err();
        assert_eq!(unmounted, MovePreflightError::TargetUnmounted(dst.clone()));

        let readonly = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
            TargetLibraryProbe {
                mounted: true,
                writable: false,
                free_space_bytes: Some(10 * 1024 * 1024 * 1024),
            },
        )
        .unwrap_err();
        assert_eq!(readonly, MovePreflightError::TargetReadOnly(dst));
    }

    #[test]
    fn preflight_enforces_required_bytes_plus_safety_margin() {
        let tmp = TempDir::new("space");
        let src = tmp.path().join("SrcLib");
        let dst = tmp.path().join("DstLib");
        let game_bytes = 500 * 1024 * 1024;
        let margin = DEFAULT_MOVE_SAFETY_MARGIN_BYTES; // 256 MiB
        let required = game_bytes + margin;
        let game = sample_game(&src, 700, game_bytes);

        // One byte short of required + margin must fail.
        let short_err = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            margin,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(required - 1),
            },
        )
        .unwrap_err();
        assert_eq!(
            short_err,
            MovePreflightError::InsufficientSpace {
                required_bytes: required,
                margin_bytes: margin,
                available_bytes: required - 1,
            }
        );

        // Unknown free space must fail.
        let unknown_err = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            margin,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: None,
            },
        )
        .unwrap_err();
        assert_eq!(unknown_err, MovePreflightError::FreeSpaceUnknown(dst.clone()));

        // Exact boundary (available == required + margin) must succeed.
        let ok = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            margin,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(required),
            },
        )
        .expect("exact required + margin should succeed");
        assert_eq!(ok.app_id, 700);
        assert_eq!(ok.game_bytes, game_bytes);
        assert_eq!(ok.margin_bytes, margin);
        assert_eq!(ok.required_bytes, required);
        assert_eq!(ok.available_bytes, required);
    }

    #[test]
    fn preflight_falls_back_to_install_dir_size_when_manifest_size_is_zero() {
        let tmp = TempDir::new("fallback-size");
        let src = tmp.path().join("SrcLib");
        let dst = tmp.path().join("DstLib");
        let game = sample_game(&src, 800, 0);
        write_bytes(&game.install_dir.join("assets.bin"), 4096);

        let margin = 1024;
        let err = preflight_move_game_with_probe(
            &game,
            &dst,
            &[],
            margin,
            TargetLibraryProbe {
                mounted: true,
                writable: true,
                free_space_bytes: Some(4096 + margin - 1),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            MovePreflightError::InsufficientSpace {
                required_bytes: 5120,
                margin_bytes: margin,
                available_bytes: 5119,
            }
        );
    }

    #[test]
    fn dir_size_skips_symlink_cycles_and_symlinked_files() {
        let tmp = TempDir::new("symlink-cycle");
        let root = tmp.path().join("compatdata/1234/pfx");
        let outside = tmp.path().join("outside");
        write_bytes(&root.join("user.reg"), 640);
        write_bytes(&outside.join("huge.bin"), 8192);

        let loop_link = root.join("dosdevices/z_loop");
        let file_link = root.join("linked.bin");
        fs::create_dir_all(loop_link.parent().unwrap()).expect("create dosdevices");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, &loop_link).expect("create dir cycle symlink");
            std::os::unix::fs::symlink(outside.join("huge.bin"), &file_link)
                .expect("create file symlink");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(&root, &loop_link).is_err()
                || std::os::windows::fs::symlink_file(outside.join("huge.bin"), &file_link).is_err()
            {
                return;
            }
        }

        // Must terminate without infinite recursion and count only real files under root.
        assert_eq!(dir_size_no_symlinks(&root), 640);
    }

    #[test]
    fn library_storage_breakdown_refuses_symlinked_steamapps() {
        let tmp = TempDir::new("symlink-steamapps");
        let real_steamapps = tmp.path().join("real_steamapps");
        write_bytes(&real_steamapps.join("common/Game/data.bin"), 4096);

        let lib = tmp.path().join("LibSymlink");
        fs::create_dir_all(&lib).expect("create lib dir");
        let link_steamapps = lib.join("steamapps");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real_steamapps, &link_steamapps)
                .expect("create steamapps symlink");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(&real_steamapps, &link_steamapps).is_err() {
                return;
            }
        }

        let breakdown = library_storage_breakdown(&lib);
        assert_eq!(breakdown.games_bytes, 0);
        assert_eq!(breakdown.used_bytes(), 0);
    }

    #[test]
    fn dir_size_respects_max_walk_depth_guard() {
        let tmp = TempDir::new("max-depth");
        let root = tmp.path().join("deep");
        let mut cursor = root.clone();
        for i in 0..=(MAX_DIR_WALK_DEPTH + 4) {
            cursor = cursor.join(format!("d{i}"));
        }
        // Place one file near the top and one past the depth guard.
        write_bytes(&root.join("d0/top.bin"), 128);
        write_bytes(&cursor.join("too_deep.bin"), 2048);

        assert_eq!(dir_size_no_symlinks(&root), 128);
    }

    #[test]
    fn library_detailed_storage_computes_per_game_and_orphaned_breakdown() {
        let tmp = TempDir::new("detailed");
        let lib = tmp.path().join("LibDetailed");
        let apps = lib.join("steamapps");

        write_bytes(&apps.join("common/GameA/main.bin"), 4096);
        write_bytes(&apps.join("shadercache/100/pipeline.foz"), 512);
        write_bytes(&apps.join("compatdata/100/pfx/system.reg"), 1024);
        write_bytes(&apps.join("workshop/content/100/mod1.pak"), 256);
        // Orphaned app 999 not in installed list:
        write_bytes(&apps.join("shadercache/999/old.foz"), 300);
        write_bytes(&apps.join("compatdata/999/pfx/user.reg"), 700);

        let detailed = library_detailed_storage(&lib, &[100]);
        assert_eq!(detailed.breakdown.games_bytes, 4096);
        assert_eq!(detailed.breakdown.shader_cache_bytes, 812);
        assert_eq!(detailed.breakdown.compat_prefixes_bytes, 1724);

        let pg = detailed.per_game.get(&100).expect("per-game entry for app 100");
        assert_eq!(pg.shader_cache_bytes, 512);
        assert_eq!(pg.compatdata_bytes, 1024);
        assert_eq!(pg.workshop_bytes, 256);

        assert_eq!(detailed.orphaned.orphaned_shader_apps, vec![999]);
        assert_eq!(detailed.orphaned.orphaned_shader_bytes, 300);
        assert_eq!(detailed.orphaned.orphaned_compat_apps, vec![999]);
        assert_eq!(detailed.orphaned.orphaned_compat_bytes, 700);
        assert_eq!(detailed.orphaned.total_bytes(), 1000);
        assert_eq!(detailed.orphaned.total_dirs(), 2);
    }
}
