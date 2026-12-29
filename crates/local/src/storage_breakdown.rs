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
    /// Verified subset of games_bytes. Never add this to used_bytes.
    #[serde(default)]
    pub dlc_bytes: Option<u64>,
    /// Bytes under `<library>/steamapps/music`.
    pub soundtracks_bytes: u64,
    /// Bytes under `<library>/steamapps/shadercache`.
    pub shader_cache_bytes: u64,
    /// Bytes under `<library>/steamapps/compatdata`.
    pub compat_prefixes_bytes: u64,
    /// Local Workshop payloads under steamapps/workshop/content (not staging files).
    #[serde(default)]
    pub workshop_bytes: u64,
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
            .saturating_add(self.workshop_bytes)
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
    read_library_snapshot(library, |apps| measured_breakdown(library, apps, &[], None))
        .unwrap_or_else(|| LibraryStorageBreakdown { library: library.to_owned(), ..Default::default() })
}

type AppDirectorySizes = Vec<(AppId, u64)>;

#[derive(Default)]
struct AuxiliaryAppDirectories {
    shader_cache: AppDirectorySizes,
    compatdata: AppDirectorySizes,
    workshop: AppDirectorySizes,
}

fn measured_breakdown(
    library: &Path,
    apps: &Path,
    installed: &[AppId],
    app_dirs: Option<&mut AuxiliaryAppDirectories>,
) -> LibraryStorageBreakdown {
    let common = apps.join("common");
    let (games_bytes, dlc_bytes) = measure_games(&common, installed);
    let (shader_dirs, compat_dirs, workshop_dirs) = match app_dirs {
        Some(dirs) => (
            Some(&mut dirs.shader_cache),
            Some(&mut dirs.compatdata),
            Some(&mut dirs.workshop),
        ),
        None => (None, None, None),
    };
    LibraryStorageBreakdown {
        library: library.to_owned(),
        games_bytes,
        dlc_bytes,
        soundtracks_bytes: dir_size_no_symlinks(&apps.join("music")),
        shader_cache_bytes: measure_auxiliary_category(&apps.join("shadercache"), shader_dirs),
        compat_prefixes_bytes: measure_auxiliary_category(&apps.join("compatdata"), compat_dirs),
        workshop_bytes: {
            let parent = apps.join("workshop");
            // Checking just the final directory would cross a redirected parent.
            if is_real_dir(&parent) {
                measure_auxiliary_category(&parent.join("content"), workshop_dirs)
            } else {
                0
            }
        },
        free_space_bytes: fs4::available_space(apps).ok(),
    }
}

// Attribute the same file observations that produce the category total. Do
// not start another walk at an App directory: that would not only resample
// files, but also reset the depth limit and the directory-identity guard.
fn measure_auxiliary_category(root: &Path, app_dirs: Option<&mut AppDirectorySizes>) -> u64 {
    let Some(app_dirs) = app_dirs else {
        return dir_size_no_symlinks(root);
    };
    // Keep separate physical directories with the same numeric ID (e.g. 2 and
    // 0002), preserving orphan directory counts and summing installed rows.
    let mut folders = std::collections::BTreeMap::<String, (AppId, u64)>::new();
    let (total, _) = measure_files(root, |path, bytes| {
        if bytes == 0 {
            // Empty or zero-byte-only directories did not produce an App row.
            return;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            return;
        };
        let mut components = relative.components();
        let (Some(std::path::Component::Normal(folder)), Some(std::path::Component::Normal(_))) =
            (components.next(), components.next())
        else {
            // A file directly under the category belongs only to its total.
            return;
        };
        let Some(name) = folder.to_str() else {
            return;
        };
        if let Some((_, sum)) = folders.get_mut(name) {
            *sum = sum.saturating_add(bytes);
        } else if name.bytes().all(|b| b.is_ascii_digit())
            && let Ok(app_id) = name.parse::<AppId>()
            && app_id != 0
        {
            folders.insert(name.to_owned(), (app_id, bytes));
        }
    });
    *app_dirs = folders.into_values().collect();
    app_dirs.sort_unstable_by_key(|&(app_id, _)| app_id);
    total
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn measure_games(common: &Path, _: &[AppId]) -> (u64, Option<u64>) {
    (dir_size_no_symlinks(common), None)
}

// The native library scan already counts each file in common. Reconcile
// explicit depot ownership against that same walk, never a second size scan.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn measure_games(common: &Path, installed: &[AppId]) -> (u64, Option<u64>) {
    use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    if installed.is_empty() { return (dir_size_no_symlinks(common), None); }
    let mut folders = GameFolders::<u64>::new();
    let (games, complete) = measure_files(common, |path, size| {
        if let Ok(rel) = path.strip_prefix(common)
            && let Some(folder) = rel.iter().next().filter(|_| rel.components().nth(1).is_some())
        {
            if let Some(bytes) = folders.get_mut(folder) {
                *bytes = bytes.saturating_add(size);
            } else {
                folders.insert(folder.to_owned(), size);
            }
        }
    });
    if !complete { return (games, None); }
    let observed = (|| {
        let parent = openat2(CWD, common.parent()?, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(), ResolveFlags::NO_SYMLINKS).ok()?;
        let mut seen = HashSet::new();
        let mut ownership = GameFolders::<FolderDepotEvidence>::new();
        for &id in installed {
            if id == 0 || !seen.insert(id) { return None; }
            let name = format!("appmanifest_{id}.acf");
            let file = fs::File::from(openat2(&parent, name.as_str(),
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
                Mode::empty(), ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV).ok()?);
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.nlink() != 1 || meta.len() > 4 * 1024 * 1024 { return None; }
            let mut text = String::new();
            (&file).take(meta.len() + 1).read_to_string(&mut text).ok()?;
            if text.len() as u64 != meta.len() || file.metadata().ok()?.modified().ok()? != meta.modified().ok()? {
                return None;
            }
            let doc = vdf::parse(&text).ok()?;
            if !single_key(&doc, "AppState") { return None; }
            let app = doc.obj("AppState")?;
            if !single_key(app, "appid") || !single_key(app, "installdir") { return None; }
            let folder = app.str("installdir")?;
            if !crate::is_valid_folder_name(folder) || app.u64("appid")? != u64::from(id) { return None; }
            if crate::manifest_has_music_config(app) { continue; }
            let folder = std::ffi::OsStr::new(folder);
            if folders.contains_key(folder) {
                ownership.entry(folder.to_owned()).or_default().observe(app)?;
            }
        }
        reconcile_library_dlc(games, &folders, &ownership)
    })();
    (games, observed)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn single_key(o: &vdf::Obj, key: &str) -> bool {
    o.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key)).count() == 1
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type GameFolders<T> = std::collections::BTreeMap<std::ffi::OsString, T>;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Eq, PartialEq)]
struct DlcDepotEvidence {
    manifest: u64,
    bytes: u64,
    dlc_app: Option<AppId>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct FolderDepotEvidence {
    depots: std::collections::BTreeMap<u32, DlcDepotEvidence>,
    largest_claim: (u64, usize),
    tagged: bool,
    ambiguous: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl FolderDepotEvidence {
    fn observe(&mut self, app: &vdf::Obj) -> Option<()> {
        // Keep the original rejection for absent/duplicate inventories, and
        // don't let a malformed alias turn a previously observed tag into zero.
        if !single_key(app, "InstalledDepots") {
            return None;
        }
        let depots = app.obj("InstalledDepots");
        self.tagged |= depots.is_some_and(|rows| {
            rows.iter().any(|(_, value)| value.get("dlcappid").is_some())
        });
        if !self.ambiguous {
            self.ambiguous = self.merge_manifest(app, depots).is_none();
        }
        Some(())
    }

    fn merge_manifest(&mut self, app: &vdf::Obj, rows: Option<&vdf::Obj>) -> Option<()> {
        if !single_key(app, "SizeOnDisk")
            || !single_key(app, "StateFlags")
            || app.u64("StateFlags")? != 4
        {
            return None;
        }
        let mut local = std::collections::HashSet::new();
        let mut declared = 0_u64;
        for (id, value) in rows?.iter() {
            let id = id.parse::<u32>().ok()?;
            let depot = value.as_obj()?;
            if id == 0
                || !local.insert(id)
                || !single_key(depot, "manifest")
                || !single_key(depot, "size")
            {
                return None;
            }
            let manifest = depot.u64("manifest").filter(|&id| id != 0)?;
            let bytes = depot.u64("size")?;
            let dlc_app = if depot.get("dlcappid").is_some() {
                if !single_key(depot, "dlcappid") {
                    return None;
                }
                Some(AppId::try_from(depot.u64("dlcappid")?).ok().filter(|&id| id != 0)?)
            } else {
                None
            };
            declared = declared.checked_add(bytes)?;
            let proof = DlcDepotEvidence { manifest, bytes, dlc_app };
            // Repeated installed records for one folder are aliases *only*
            // when all physical and attribution evidence agrees.
            if *self.depots.entry(id).or_insert(proof) != proof {
                return None;
            }
        }
        if app.u64("SizeOnDisk")? != declared {
            return None;
        }
        self.largest_claim = self.largest_claim.max((declared, local.len()));
        Some(())
    }

    fn verified_dlc(&self, measured: u64) -> Option<u64> {
        // One complete manifest must attest the independently walked folder.
        // Summing several partial lists that happen to equal the size would
        // not establish that their files are disjoint. Exact matching subsets
        // of that complete inventory may be repeated by another app manifest.
        if self.ambiguous
            || !self.tagged
            || measured == 0
            || self.largest_claim != (measured, self.depots.len())
        {
            return None;
        }
        self.depots
            .values()
            .filter(|proof| proof.dlc_app.is_some())
            .try_fold(0_u64, |n, proof| n.checked_add(proof.bytes))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn reconcile_library_dlc(
    games: u64,
    folders: &GameFolders<u64>,
    evidence: &GameFolders<FolderDepotEvidence>,
) -> Option<u64> {
    let mut total = None::<u64>;
    for (folder, proof) in evidence {
        if !proof.tagged {
            continue;
        }
        let contribution = proof.verified_dlc(*folders.get(folder)?)?;
        total = Some(total.unwrap_or(0).checked_add(contribution)?);
    }
    total.filter(|&bytes| bytes <= games)
}

#[cfg(test)]
fn installed_dlc_subset(app: &vdf::Obj, measured: u64) -> Option<u64> {
    let mut evidence = FolderDepotEvidence::default();
    evidence.observe(app)?;
    evidence.verified_dlc(measured)
}

// Never present the underlying internal volume as a removed card just because
// an old steamapps directory remained on the mountpoint. Recheck after the
// potentially long read as well. The launch probe is read-only (accepts ro).
fn read_library_snapshot<T>(library: &Path, read: impl FnOnce(&Path) -> T) -> Option<T> {
    let apps = library.join("steamapps");
    if !is_real_dir(&apps) { return None; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let expected = if crate::odin_storage::is_removable_path(library) {
        Some(crate::odin_storage::LibraryId::for_launch(library).ok()?)
    } else { None };
    let value = read(&apps);
    if !is_real_dir(&apps) { return None; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(previous) = expected
        && crate::odin_storage::LibraryId::for_launch(library).ok().as_ref() != Some(&previous) {
        return None;
    }
    Some(value)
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
        self.orphaned_shader_apps.len().saturating_add(self.orphaned_compat_apps.len())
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
    read_library_snapshot(library, |apps| detailed_at(library, apps, installed_app_ids))
        .unwrap_or_else(|| LibraryDetailedStorage {
            breakdown: LibraryStorageBreakdown { library: library.to_owned(), ..Default::default() },
            ..Default::default()
        })
}

fn detailed_at(library: &Path, steamapps: &Path, installed_app_ids: &[AppId]) -> LibraryDetailedStorage {
    let mut app_dirs = AuxiliaryAppDirectories::default();
    let breakdown = measured_breakdown(library, steamapps, installed_app_ids, Some(&mut app_dirs));
    let mut per_game: std::collections::BTreeMap<AppId, PerGameStorageBreakdown> =
        std::collections::BTreeMap::new();
    let mut orphaned = OrphanedStorageSummary::default();

    let installed_set: std::collections::HashSet<AppId> =
        installed_app_ids.iter().copied().collect();

    for (app_id, bytes) in app_dirs.shader_cache {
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

    for (app_id, bytes) in app_dirs.compatdata {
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

    for (app_id, bytes) in app_dirs.workshop {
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
    directory_measurement(root).0
}

// The display may show known bytes from accessible siblings. Move preflight
// must distinguish that lower bound from a complete byte count (including
// an honestly empty directory). No interrupted/denied scan estimates zero.
fn directory_measurement(root: &Path) -> (u64, bool) {
    measure_files(root, |_, _| {})
}

fn measure_files(root: &Path, mut observe: impl FnMut(&Path, u64)) -> (u64, bool) {
    if !is_real_dir(root) { return (0, false); }
    let mut complete = true;
    let mut total = 0u64;
    #[cfg(unix)]
    let mut visited = HashSet::new();
    let mut stack = vec![(root.to_owned(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        // A queued directory may have been unplugged or replaced by a link.
        if !is_real_dir(&dir) { complete = false; continue; }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(meta) = fs::symlink_metadata(&dir) else { complete = false; continue; };
            if !visited.insert((meta.dev(), meta.ino())) { complete = false; continue; }
        }
        let Ok(entries) = fs::read_dir(&dir) else { complete = false; continue; };
        for entry in entries {
            let Ok(entry) = entry else { complete = false; continue; };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { complete = false; continue; };
            if crate::is_symlink_or_reparse(&meta) {
                complete = false;
            } else if meta.is_file() {
                observe(&path, meta.len());
                match total.checked_add(meta.len()) {
                    Some(next) => total = next,
                    None => { total = u64::MAX; complete = false; }
                }
            } else if meta.is_dir() && depth < MAX_DIR_WALK_DEPTH {
                stack.push((path, depth + 1));
            } else {
                complete = false;
            }
        }
    }
    (total, complete)
}

/// Query free space for `library` without walking up to a parent filesystem.
fn free_space_for_library(library: &Path) -> Option<u64> {
    read_library_snapshot(library, |apps| fs4::available_space(apps).ok()).flatten()
}

fn is_real_dir(path: &Path) -> bool {
    if path.as_os_str().is_empty() || path.components().any(|p| p == std::path::Component::ParentDir) {
        return false;
    }
    // lstat(leaf) alone follows a junction or symlink anywhere above it.
    let Ok(absolute) = std::path::absolute(path) else { return false; };
    let chain: Vec<_> = absolute.ancestors().collect();
    chain.into_iter().rev().all(|p| fs::symlink_metadata(p)
        .is_ok_and(|m| !crate::is_symlink_or_reparse(&m) && m.is_dir()))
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
        let free_space_bytes = free_space_for_library(target_library);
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
    #[error("cannot determine the complete move payload at {}", .0.display())]
    SourceSizeUnknown(PathBuf),
    #[error("destination already contains an install or manifest; nothing will be overwritten: {}", .0.display())]
    DestinationOccupied(PathBuf),
    #[error("cannot safely inspect the selected destination: {}", .0.display())]
    DestinationUnverified(PathBuf),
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
    check_destination_vacant(game, target_library)?;
    Ok(report)
}

fn selected_move_folder(game: &InstalledGame) -> Result<&std::ffi::OsStr, MovePreflightError> {
    let bad = || MovePreflightError::SourceUnavailable(game.library.clone());
    if game.app_id == 0 || !game.library.is_absolute()
        || game.library.components().any(|c| c == std::path::Component::ParentDir)
        || game.install_dir.parent() != Some(game.library.join("steamapps/common").as_path()) {
        return Err(bad());
    }
    game.install_dir.file_name().filter(|n| n.to_str().is_some_and(crate::is_valid_folder_name))
        .ok_or_else(bad)
}

// Never merge a partial copy, an unregistered local game/save folder, or a
// leftover ACF. The locked publisher independently rechecks before writing.
fn check_destination_vacant(game: &InstalledGame, target: &Path) -> Result<(), MovePreflightError> {
    let folder = selected_move_folder(game)?;
    let apps = target.join("steamapps");
    if !is_real_dir(&apps) { return Err(MovePreflightError::DestinationUnverified(apps)); }
    let check_absent = |p: PathBuf| match fs::symlink_metadata(&p) {
        Ok(_) => Err(MovePreflightError::DestinationOccupied(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(MovePreflightError::DestinationUnverified(p)),
    };
    check_absent(apps.join(format!("appmanifest_{}.acf", game.app_id)))?;
    let common = apps.join("common");
    match fs::symlink_metadata(&common) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(m) if m.is_dir() && !crate::is_symlink_or_reparse(&m) => check_absent(common.join(folder)),
        _ => Err(MovePreflightError::DestinationUnverified(common)),
    }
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

    // Validate the selected copy before inspecting a fallback path.
    selected_move_folder(game)?;
    let game_bytes = if game.size_on_disk > 0 || rename_reserve.is_some() {
        game.size_on_disk
    } else {
        let (known_bytes, complete) = directory_measurement(&game.install_dir);
        if !complete {
            return Err(MovePreflightError::SourceSizeUnknown(game.install_dir.clone()));
        }
        known_bytes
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
            let base = std::env::temp_dir().canonicalize().expect("resolve temporary directory");
            loop {
                let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
                let path = base.join(format!("aurora-storage-breakdown-{label}-{}-{seq}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("cannot create exclusive storage fixture: {e}"),
                }
            }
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
    fn missing_move_payload_is_not_a_successful_zero_byte_estimate() {
        let tmp = TempDir::new("unknown-payload");
        let source = tmp.path().join("internal");
        let game = sample_game(&source, 13, 0);
        let probe = TargetLibraryProbe { mounted: true, writable: true, free_space_bytes: Some(1) };
        let review = || preflight_move_game_with_probe(&game, &tmp.path().join("card"), &[], 1, probe);
        assert_eq!(review().unwrap_err(), MovePreflightError::SourceSizeUnknown(game.install_dir.clone()));
        fs::create_dir_all(&game.install_dir).unwrap();
        assert_eq!(review().unwrap().game_bytes, 0);
    }

    #[test]
    fn both_directions_preserve_partial_destination_saves_and_exact_manifest() {
        let tmp = TempDir::new("no-merge");
        let roots = [tmp.path().join("internal"), tmp.path().join("EG8Y7")];
        for root in &roots { fs::create_dir_all(root.join("steamapps/common")).unwrap(); }
        for (source, target) in [(&roots[0], &roots[1]), (&roots[1], &roots[0])] {
            let game = sample_game(source, 618, 8);
            let name = target.join("steamapps/common/TestGame");
            let save = name.join("slot.sav");
            let manifest = target.join("steamapps/appmanifest_618.acf");
            let neighbor = target.join("steamapps/appmanifest_6180.acf");
            fs::write(&neighbor, b"keep sibling").unwrap();
            assert!(check_destination_vacant(&game, target).is_ok());
            fs::create_dir(&name).unwrap();
            fs::write(&save, b"keep local edit").unwrap();
            assert_eq!(check_destination_vacant(&game, target).unwrap_err(),
                MovePreflightError::DestinationOccupied(name.clone()));
            fs::write(&manifest, b"uncertain partial copy").unwrap();
            assert_eq!(check_destination_vacant(&game, target).unwrap_err(),
                MovePreflightError::DestinationOccupied(manifest.clone()));
            assert_eq!(fs::read(save).unwrap(), b"keep local edit");
            assert_eq!(fs::read(manifest).unwrap(), b"uncertain partial copy");
            assert_eq!(fs::read(neighbor).unwrap(), b"keep sibling");
        }
    }

    #[test]
    fn cancelled_staged_copy_never_publishes_or_retires_local_saves() {
        use crate::manage::{move_game_checked, MoveStep, Progress};
        use std::cell::Cell;

        let tmp = TempDir::new("interrupt");
        for (case, from, to) in [("outbound", "internal", "EG8Y7"), ("return", "EG8Y7", "internal")] {
            let src = tmp.path().join(case).join(from);
            let dst = tmp.path().join(case).join(to);
            let game = sample_game(&src, 618, 0);
            let acf = br#""AppState" { "appid" "618" "name" "Fixture" "installdir" "TestGame" "StateFlags" "4" }"#;
            let source_acf = src.join("steamapps/appmanifest_618.acf");
            let save = game.install_dir.join("saves/slot.sav");
            write_bytes(&save, 12);
            fs::write(&source_acf, acf).unwrap();
            let other = dst.join("steamapps/common/neighbor/saves/slot.sav");
            write_bytes(&other, 7);
            let progress = Progress::default();
            let copying = Cell::new(false);
            let interrupted = Cell::new(false);
            let result = move_game_checked(&game, &dst, &progress, false, |step| {
                match step {
                    MoveStep::Copy(_) => copying.set(true),
                    MoveStep::Prepare if copying.get() => {
                        // Staging has completed; cancel before publishing or retiring source.
                        interrupted.set(true);
                        progress.cancel.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
                Ok(())
            });
            assert!(interrupted.get() && result.is_err());
            assert_eq!(fs::read(&save).unwrap(), vec![0xab; 12]);
            assert_eq!(fs::read(&source_acf).unwrap(), acf.as_slice());
            assert_eq!(fs::read(&other).unwrap(), vec![0xab; 7]);
            assert!(check_destination_vacant(&game, &dst).is_ok());
            assert_eq!(fs::read_dir(dst.join("steamapps/common")).unwrap().count(), 1);
        }
    }

    #[test]
    fn reject_redirected_library_ancestor_for_free_space_and_all_categories() {
        let tmp = TempDir::new("ancestor-link");
        let outside = tmp.path().join("actual");
        let alias = tmp.path().join("redirected");
        let lib = alias.join("library");
        write_bytes(&outside.join("library/steamapps/common/title/payload"), 927);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&outside, &alias).is_err() { return; }
        assert_eq!(library_storage_breakdown(&lib).free_space_bytes, None);
        assert_eq!(library_detailed_storage(&lib, &[17]).breakdown.used_bytes(), 0);
        assert_eq!(directory_measurement(&lib), (0, false));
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
    fn w52_storage_dlc_is_only_a_verified_subset_of_common() {
        let text = r#""StateFlags" "4" "SizeOnDisk" "100" "InstalledDepots" {
            "11" { "manifest" "88" "size" "72" }
            "12" { "manifest" "89" "size" "28" "dlcappid" "17" }
        }"#;
        let check = |text: &str, bytes| installed_dlc_subset(&vdf::parse(text).unwrap(), bytes);
        assert_eq!(check(text, 100), Some(28));
        assert_eq!(check(text, 99), None);
        assert_eq!(check(&text.replace("dlcappid", "unrelated"), 100), None);
        assert_eq!(check(&text.replace("\"12\"", "\"11\""), 100), None);
        assert_eq!(check(&text.replace("\"28\"", "\"29\""), 100), None);
        assert_eq!(check(&text.replace("\"17\"", "\"17\" \"DlcAppID\" \"18\""), 100), None);
        let sample = LibraryStorageBreakdown { games_bytes: 100, dlc_bytes: Some(28), ..Default::default() };
        assert_eq!(sample.used_bytes(), 100);
    }

    const FULL_DLC_CLAIM: &str = r#""StateFlags" "4" "SizeOnDisk" "100" "InstalledDepots" {
        "11" { "manifest" "88" "size" "72" }
        "12" { "manifest" "89" "size" "28" "dlcappid" "17" }
    }"#;

    const DLC_ALIAS_CLAIM: &str = r#""StateFlags" "4" "SizeOnDisk" "28" "InstalledDepots" {
        "12" { "manifest" "89" "size" "28" "dlcappid" "17" }
    }"#;

    #[test]
    fn w52_storage_dlc_counts_only_one_copy_of_each_matching_depot_in_a_folder() {
        let check = |claims: &[&str]| {
            let mut proof = FolderDepotEvidence::default();
            for claim in claims {
                proof.observe(&vdf::parse(claim).unwrap()).unwrap();
            }
            assert_eq!(proof.verified_dlc(100), Some(28));
            assert_eq!(proof.verified_dlc(128), None);
        };
        check(&[FULL_DLC_CLAIM, DLC_ALIAS_CLAIM, FULL_DLC_CLAIM]);
        check(&[DLC_ALIAS_CLAIM, FULL_DLC_CLAIM]);
    }

    #[test]
    fn w52_storage_dlc_keeps_conflicting_or_incomplete_same_folder_claims_unknown() {
        let base_only = r#""StateFlags" "4" "SizeOnDisk" "72" "InstalledDepots" {
            "11" { "manifest" "88" "size" "72" }
        }"#;
        let no_metadata = r#""StateFlags" "4" "SizeOnDisk" "0" "InstalledDepots" {}
            "SharedDepots" { "12" "1" }"#;
        let conflicting_claims = [
            DLC_ALIAS_CLAIM.replace("\"89\"", "\"91\""),
            DLC_ALIAS_CLAIM.replace("\"17\"", "\"18\""),
            DLC_ALIAS_CLAIM.replace("\"28\"", "\"29\""),
            DLC_ALIAS_CLAIM.replace(" \"dlcappid\" \"17\"", ""),
            DLC_ALIAS_CLAIM.replace("\"SizeOnDisk\" \"28\"", "\"SizeOnDisk\" \"100\""),
            DLC_ALIAS_CLAIM.replace("\"StateFlags\" \"4\"", "\"StateFlags\" \"6\""),
        ];
        for conflict in &conflicting_claims {
            let mut proof = FolderDepotEvidence::default();
            proof.observe(&vdf::parse(conflict).unwrap()).unwrap();
            proof.observe(&vdf::parse(FULL_DLC_CLAIM).unwrap()).unwrap();
            assert_eq!(proof.verified_dlc(100), None);
        }
        let mut partial = FolderDepotEvidence::default();
        partial.observe(&vdf::parse(base_only).unwrap()).unwrap();
        partial.observe(&vdf::parse(DLC_ALIAS_CLAIM).unwrap()).unwrap();
        assert_eq!(partial.verified_dlc(100), None, "no complete folder witness");

        let mut reference_only = FolderDepotEvidence::default();
        reference_only.observe(&vdf::parse(no_metadata).unwrap()).unwrap();
        assert_eq!(reference_only.verified_dlc(100), None);
    }

    #[test]
    fn w52_storage_dlc_does_not_pool_evidence_across_folders_or_volumes() {
        let directory = |manifest: &str| {
            let mut proof = FolderDepotEvidence::default();
            proof.observe(&vdf::parse(manifest).unwrap()).unwrap();
            proof
        };
        let main = "Game".into();
        let other = "DifferentHome".into();
        let primary = GameFolders::from([(main, directory(FULL_DLC_CLAIM))]);
        let sibling = GameFolders::from([(other, directory(DLC_ALIAS_CLAIM))]);
        // Same numeric depot in physically separate folders is not a duplicate
        // and a partial alias cannot make another library's folder measurable.
        assert_eq!(reconcile_library_dlc(
            100, &GameFolders::from([("Game".into(), 100)]), &primary,
        ), Some(28));
        assert_eq!(reconcile_library_dlc(
            28, &GameFolders::from([("DifferentHome".into(), 28)]), &sibling,
        ), Some(28));
        assert_eq!(reconcile_library_dlc(
            100, &GameFolders::from([("DifferentHome".into(), 100)]), &sibling,
        ), None);
        let mut both = primary;
        both.extend(sibling);
        assert_eq!(reconcile_library_dlc(
            128, &GameFolders::from([("Game".into(), 100), ("DifferentHome".into(), 28)]), &both,
        ), Some(56));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_storage_dlc_native_scan_uses_only_each_librarys_matching_manifests() {
        let temp = TempDir::new("verified-dlc-ownership");
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let fixture = |library: &Path, id, folder, claim| {
            fs::write(
                library.join("steamapps").join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "installdir" "{folder}" {claim} }}"#),
            )
            .unwrap();
        };
        write_bytes(&first.join("steamapps/common/title/payload.bin"), 100);
        fixture(&first, 1, "title", FULL_DLC_CLAIM);
        fixture(&first, 2, "title", DLC_ALIAS_CLAIM);
        write_bytes(&second.join("steamapps/common/title/payload.bin"), 100);
        fixture(&second, 2, "title", DLC_ALIAS_CLAIM);
        let a = library_detailed_storage(&first, &[1, 2]).breakdown;
        let b = library_detailed_storage(&second, &[2]).breakdown;
        assert_eq!((a.games_bytes, a.dlc_bytes, a.used_bytes()), (100, Some(28), 100));
        assert_eq!((b.games_bytes, b.dlc_bytes, b.used_bytes()), (100, None, 100));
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
        write_bytes(&apps.join("workshop/content/1234/asset.pack"), 64);
        write_bytes(&apps.join("workshop/downloads/incomplete"), 17);
        // Uncategorized files (e.g. manifests) should not inflate category totals.
        write_bytes(&apps.join("appmanifest_1234.acf"), 999);

        let b = library_storage_breakdown(&lib);
        assert_eq!(b.library, lib);
        assert_eq!(b.games_bytes, 3072);
        assert_eq!(b.soundtracks_bytes, 512);
        assert_eq!(b.shader_cache_bytes, 256);
        assert_eq!(b.compat_prefixes_bytes, 128);
        assert_eq!(b.workshop_bytes, 64);
        assert_eq!(b.used_bytes(), 3072 + 512 + 256 + 128 + 64);
        assert!(b.free_space_bytes.is_some());
        assert!(b.category_fraction(b.games_bytes) >= 0.0);
        assert!(b.category_fraction(b.games_bytes) <= 1.0);
    }

    #[test]
    fn wave32_legacy_snapshot_defaults_only_missing_workshop_category() {
        let saved = r#"{"library":"demo","games_bytes":9,"soundtracks_bytes":0,"shader_cache_bytes":3,"compat_prefixes_bytes":2,"free_space_bytes":null}"#;
        let snapshot: LibraryStorageBreakdown = serde_json::from_str(saved).unwrap();
        assert_eq!((snapshot.workshop_bytes, snapshot.used_bytes()), (0, 14));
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

    #[test]
    fn detailed_auxiliary_totals_include_unattributed_files_without_creating_app_rows() {
        let tmp = TempDir::new("detailed-single-app-walk");
        let lib = tmp.path().join("Lib");
        let apps = lib.join("steamapps");

        write_bytes(&apps.join("shadercache/100/main.foz"), 11);
        write_bytes(&apps.join("shadercache/0100/nested/main.foz"), 13);
        write_bytes(&apps.join("shadercache/9/old.foz"), 17);
        write_bytes(&apps.join("shadercache/2/old.foz"), 19);
        write_bytes(&apps.join("shadercache/0002/old.foz"), 5);
        write_bytes(&apps.join("shadercache/misc/100/data"), 23);
        write_bytes(&apps.join("shadercache/700"), 29);
        write_bytes(&apps.join("shadercache/0/data"), 31);
        write_bytes(&apps.join("shadercache/+100/data"), 37);
        write_bytes(&apps.join("shadercache/4294967296/data"), 41);
        write_bytes(&apps.join("shadercache/8/zero"), 0);
        fs::create_dir_all(apps.join("shadercache/3")).unwrap();

        write_bytes(&apps.join("compatdata/100/pfx/a"), 43);
        write_bytes(&apps.join("compatdata/9/pfx/old"), 47);
        write_bytes(&apps.join("compatdata/flat"), 53);
        write_bytes(&apps.join("workshop/content/100/item/a"), 59);
        write_bytes(&apps.join("workshop/content/9/item/old"), 61);
        write_bytes(&apps.join("workshop/content/777"), 67);
        write_bytes(&apps.join("workshop/downloads/100/staging"), 71);

        let detailed = library_detailed_storage(&lib, &[100, 700, 777, 8, 3]);
        let summary = library_storage_breakdown(&lib);
        assert_eq!(detailed.breakdown.shader_cache_bytes, 226);
        assert_eq!(detailed.breakdown.compat_prefixes_bytes, 143);
        assert_eq!(detailed.breakdown.workshop_bytes, 187);
        assert_eq!(detailed.breakdown.used_bytes(), summary.used_bytes());
        assert_eq!(detailed.per_game.keys().copied().collect::<Vec<_>>(), [100]);
        let row = detailed.per_game[&100];
        assert_eq!(
            (row.shader_cache_bytes, row.compatdata_bytes, row.workshop_bytes),
            (24, 43, 59),
        );
        assert_eq!(detailed.orphaned.orphaned_shader_apps, [2, 2, 9]);
        assert_eq!(detailed.orphaned.orphaned_shader_bytes, 41);
        assert_eq!(detailed.orphaned.orphaned_compat_apps, [9]);
        assert_eq!(detailed.orphaned.orphaned_compat_bytes, 47);
        assert_eq!(detailed.orphaned.total_dirs(), 4);
    }

    #[test]
    fn detailed_app_does_not_reset_category_depth_limit() {
        let tmp = TempDir::new("detailed-single-depth");
        let lib = tmp.path().join("Lib");
        let root = lib.join("steamapps/shadercache");
        let mut last_allowed = root.join("100");
        for _ in 1..MAX_DIR_WALK_DEPTH {
            last_allowed.push("d");
        }
        write_bytes(&root.join("cache.bin"), 5);
        write_bytes(&last_allowed.join("observed"), 7);
        write_bytes(&last_allowed.join("d/not-observed"), 113);

        let detailed = library_detailed_storage(&lib, &[100]);
        assert_eq!(detailed.breakdown.shader_cache_bytes, 12);
        assert_eq!(detailed.per_game[&100].shader_cache_bytes, 7);
        // The old second walk from App 100 would have included 113 extra
        // bytes because its depth started one directory below the category.
        assert_eq!(detailed.orphaned.total_bytes(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn detailed_walk_skips_links_without_using_their_app_ids() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("detailed-single-links");
        let lib = tmp.path().join("Lib");
        let apps = lib.join("steamapps");
        let outside = tmp.path().join("unrelated-synthetic");
        write_bytes(&outside.join("content/100/other"), 113);
        write_bytes(&apps.join("shadercache/100/same-app"), 17);
        symlink(&outside, apps.join("shadercache/9")).unwrap();
        symlink(&outside, apps.join("workshop")).unwrap();
        symlink(
            outside.join("content/100/other"),
            apps.join("shadercache/100/link"),
        )
        .unwrap();

        let detailed = library_detailed_storage(&lib, &[100]);
        assert_eq!(detailed.breakdown.shader_cache_bytes, 17);
        assert_eq!(detailed.per_game[&100].shader_cache_bytes, 17);
        assert!(detailed.orphaned.orphaned_shader_apps.is_empty());
        assert_eq!(detailed.breakdown.workshop_bytes, 0);
        assert_eq!(detailed.per_game[&100].workshop_bytes, 0);
    }
}
