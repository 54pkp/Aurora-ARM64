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

/// A single filesystem-capacity observation. Never infer total capacity from
/// the sum of file lengths or count one mount's available bytes per library.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VolumeCapacity {
    pub total: u64,
    pub available: u64,
}

impl VolumeCapacity {
    pub fn measured(total: u64, available: u64) -> Option<Self> {
        (total > 0 && available <= total).then_some(Self { total, available })
    }

    pub fn used(self) -> Option<u64> {
        Self::measured(self.total, self.available)?;
        self.total.checked_sub(self.available)
    }

    pub fn fraction(self, bytes: u64) -> Option<f32> {
        Self::measured(self.total, self.available)?;
        (bytes <= self.total).then_some((bytes as f64 / self.total as f64) as f32)
    }

    pub(crate) fn probe(path: &Path) -> Option<Self> {
        let stat = fs4::statvfs(path).ok()?;
        Self::measured(stat.total_space(), stat.available_space())
    }
}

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
    /// Legacy gate: available bytes only when this library's classification
    /// is authoritative. Independent volume capacity lives in the batch receipt.
    pub free_space_bytes: Option<u64>,
}

/// Verified, already-authorized regular media file belonging to one account on
/// the current live filesystem. Callers must pass only files already validated
/// under their existing owner/login/mount proof; this never grants new read
/// permissions or reads another account's directories.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AccountedMediaFile {
    pub path: PathBuf,
    pub expected_bytes: u64,
}

/// Owner-scoped media proof attached to a volume accounting pass.
/// `Unverified` keeps Media/Non-Steam Unknown instead of mixing samples or
/// fabricating zero. `Verified(vec![])` attests a real zero on this volume.
#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub enum VolumeMediaClaim {
    #[default]
    Unverified,
    Verified(Vec<AccountedMediaFile>),
}

/// Per-root media claim passed into `libraries_accounted_storage_with_media`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RootMediaRequest {
    pub root: PathBuf,
    pub claim: VolumeMediaClaim,
}

/// How the physical volume ledger accounts for owner-scoped screenshots and
/// recordings alongside `steamapps/music`.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VolumeMediaState {
    /// Legacy / music-only accounting pass (no owner media claim attached).
    #[default]
    MusicOnly,
    /// Owner screenshots and recordings were verified on this exact live
    /// volume during the same capacity accounting pass and folded once per
    /// real file into `music` (Media).
    Verified,
    /// Owner media verification was required/attempted for this volume but
    /// could not be proved (scanning, unavailable, off-volume/remount, or
    /// account changed). Media and Non-Steam residual must stay Unknown.
    Unverified,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VolumeCategoryTotals {
    /// Unique, completed logical payload bytes. Not a per-file allocated
    /// extent claim; incompatible sparse/compressed observations are unknown.
    pub games: u64,
    pub music: u64,
    pub shaders: u64,
    pub compatdata: u64,
    pub workshop: u64,
    pub dlc: Option<u64>,
    #[serde(default)]
    pub media_state: VolumeMediaState,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VolumeStorageUsage {
    pub capacity: Option<VolumeCapacity>,
    pub categories: Option<VolumeCategoryTotals>,
}

impl VolumeStorageUsage {
    /// Physical capacity is independent of file-category completeness.
    pub fn category_fraction(self, bytes: u64) -> Option<f32> {
        self.categories?;
        let capacity = self.capacity?;
        (bytes <= capacity.used()?).then(|| capacity.fraction(bytes)).flatten()
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct VolumeAccountSnapshot {
    /// Selected roots that belong to this single live capacity observation.
    pub roots: Vec<PathBuf>,
    pub usage: VolumeStorageUsage,
    /// Alias/read errors mean per-root app attribution is not authoritative.
    pub app_usage_complete: bool,
}

#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub struct StorageAccountingSnapshot {
    /// Raw scoped library measurements, not additive capacity receipts.
    pub libraries: Vec<LibraryDetailedStorage>,
    /// Exactly one volume receipt per proven domain; unavailable roots retain
    /// their own fallback library row, never inherit a different volume.
    pub volumes: Vec<VolumeAccountSnapshot>,
}

impl LibraryStorageBreakdown {
    /// Checked sum of the raw lower-bound observations, not physical usage.
    pub fn checked_used_bytes(&self) -> Option<u64> {
        [self.games_bytes, self.soundtracks_bytes, self.shader_cache_bytes,
            self.compat_prefixes_bytes, self.workshop_bytes]
            .into_iter().try_fold(0u64, u64::checked_add)
    }

    /// Historical accounted-content ratio only. This is not the fraction of
    /// physical capacity; use VolumeStorageUsage::category_fraction for that.
    pub fn checked_accounted_fraction(&self, bytes: u64) -> Option<f32> {
        let total = self.checked_used_bytes()?.checked_add(self.free_space_bytes?)?;
        (total > 0 && bytes <= total).then_some((bytes as f64 / total as f64) as f32)
    }
    /// Sum of all accounted Steam content categories in this library.
    pub fn used_bytes(&self) -> u64 {
        // Compatibility lower-bound accessor; callers doing accounting use
        // the checked volume receipt, never this numeric overflow sentinel.
        self.checked_used_bytes().unwrap_or(0)
    }

    /// Accounted Steam content plus available free space on the library volume.
    pub fn total_accounted_bytes(&self) -> u64 {
        // Not a capacity probe. Preserve the historical convenience method,
        // but never fabricate a sum on absent free space or overflow.
        self.checked_used_bytes().and_then(|n| n.checked_add(self.free_space_bytes?)).unwrap_or(0)
    }

    /// Fraction of `total_accounted_bytes()` occupied by `bytes`, in `0.0..=1.0`.
    pub fn category_fraction(&self, bytes: u64) -> f32 {
        self.checked_accounted_fraction(bytes).unwrap_or(0.0)
    }
}

/// Compute the per-category storage breakdown for one Steam library root.
///
/// Missing category folders count as `0` bytes. Symlinks and Windows reparse
/// points are never followed, including at `<library>` or `<library>/steamapps`.
pub fn library_storage_breakdown(library: &Path) -> LibraryStorageBreakdown {
    library_detailed_storage(library, &[]).breakdown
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
    ledger: &mut AccountingLedger,
    capacity: Option<VolumeCapacity>,
) -> LibraryStorageBreakdown {
    let common = apps.join("common");
    let (games_bytes, dlc_bytes) = measure_games(&common, installed, ledger);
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
        soundtracks_bytes: measure_accounted_files(&apps.join("music"), 1, ledger, |_, _| {}),
        shader_cache_bytes: measure_auxiliary_category(&apps.join("shadercache"), shader_dirs, 2, ledger),
        compat_prefixes_bytes: measure_auxiliary_category(&apps.join("compatdata"), compat_dirs, 3, ledger),
        workshop_bytes: {
            let parent = apps.join("workshop");
            // Missing workshop and deliberately excluded links are not a
            // failed observation; unreadable/foreign parents are unknown.
            if is_real_dir(&parent) {
                measure_auxiliary_category(&parent.join("content"), workshop_dirs, 4, ledger)
            } else {
                if !excluded_or_absent(&parent) { ledger.complete = false; }
                0
            }
        },
        free_space_bytes: capacity.map(|c| c.available),

    }
}

fn parse_app_dir_name(folder: &std::ffi::OsStr) -> Option<(&str, AppId)> {
    let name = folder.to_str()?;
    if !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let app_id = name.parse::<AppId>().ok()?;
    (app_id != 0).then_some((name, app_id))
}

// Attribute the same file observations that produce the category total. Do
// not start another walk at an App directory: that would not only resample
// files, but also reset the depth limit and the directory-identity guard.
fn measure_auxiliary_category(root: &Path, app_dirs: Option<&mut AppDirectorySizes>,
    category: usize, ledger: &mut AccountingLedger) -> u64 {
    let Some(app_dirs) = app_dirs else {
        return measure_accounted_files(root, category, ledger, |_, _| {});
    };
    // Keep separate physical directories with the same numeric ID (e.g. 2 and
    // 0002), preserving real empty/zero-byte orphan directory counts and
    // summing installed rows.
    let mut folders = std::collections::BTreeMap::<String, (AppId, u64)>::new();
    let total = measure_accounted_tree(root, category, ledger, |observation| match observation {
        AccountObservation::ChildDir(dir) => {
            if !matches!(category, 2 | 3) {
                return;
            }
            let Ok(relative) = dir.strip_prefix(root) else {
                return;
            };
            let mut components = relative.components();
            let (Some(std::path::Component::Normal(folder)), None) =
                (components.next(), components.next())
            else {
                return;
            };
            if let Some((name, app_id)) = parse_app_dir_name(folder) {
                folders.entry(name.to_owned()).or_insert((app_id, 0));
            }
        }
        AccountObservation::File(path, bytes) => {
            if bytes == 0 {
                // Zero-byte files still leave empty/zero-byte orphan dirs
                // registered via ChildDir without inflating installed rows.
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
            let Some((name, app_id)) = parse_app_dir_name(folder) else {
                return;
            };
            if let Some((_, sum)) = folders.get_mut(name) {
                *sum = sum.saturating_add(bytes);
            } else {
                folders.insert(name.to_owned(), (app_id, bytes));
            }
        }
    });
    *app_dirs = folders.into_values().collect();
    app_dirs.sort_unstable_by_key(|&(app_id, _)| app_id);
    total
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn measure_games(common: &Path, _: &[AppId], ledger: &mut AccountingLedger) -> (u64, Option<u64>) {
    (measure_accounted_files(common, 0, ledger, |_, _| {}), None)
}

// The native library scan already counts each file in common. Reconcile
// explicit depot ownership against that same walk, never a second size scan.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn measure_games(common: &Path, installed: &[AppId], ledger: &mut AccountingLedger) -> (u64, Option<u64>) {
    use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    if installed.is_empty() { return (measure_accounted_files(common, 0, ledger, |_, _| {}), None); }
    let mut folders = GameFolders::<u64>::new();
    let games = measure_accounted_files(common, 0, ledger, |path, size| {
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
    if !ledger.complete || ledger.duplicate || !ledger.game_scope_complete { return (games, None); }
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
    let requests = libraries.iter().map(|lib| (lib.clone(), Vec::new())).collect::<Vec<_>>();
    libraries_accounted_storage(&requests).libraries.into_iter().map(|detail| detail.breakdown).collect()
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

/// Evidence status for orphaned `shadercache`/`compatdata` residue.
/// Distinguishes an incomplete/aliased/unavailable scan from confirmed zero
/// residue and conservatively confirmed residue (including zero-byte dirs).
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum OrphanedStorageEvidence {
    #[default]
    Unverified,
    ConfirmedEmpty,
    Confirmed,
}

/// Orphaned `shadercache/<app_id>` and `compatdata/<app_id>` directories whose
/// `app_id` is no longer present in the library's installed games list.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct OrphanedStorageSummary {
    pub orphaned_shader_apps: Vec<AppId>,
    pub orphaned_shader_bytes: u64,
    pub orphaned_compat_apps: Vec<AppId>,
    pub orphaned_compat_bytes: u64,
    #[serde(default)]
    pub evidence: OrphanedStorageEvidence,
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

    pub fn evidence(&self) -> OrphanedStorageEvidence {
        self.evidence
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
    libraries_accounted_storage(&[(library.to_owned(), installed_app_ids.to_vec())])
        .libraries.pop().unwrap_or_default()
}

fn detailed_at(library: &Path, steamapps: &Path, installed_app_ids: &[AppId],
    ledger: &mut AccountingLedger, capacity: Option<VolumeCapacity>) -> LibraryDetailedStorage {
    let mut app_dirs = AuxiliaryAppDirectories::default();
    let breakdown = measured_breakdown(library, steamapps, installed_app_ids,
        Some(&mut app_dirs), ledger, capacity);
    let mut per_game: std::collections::BTreeMap<AppId, PerGameStorageBreakdown> =
        std::collections::BTreeMap::new();
    let mut orphaned = OrphanedStorageSummary::default();

    let installed_set: std::collections::HashSet<AppId> =
        installed_app_ids.iter().copied().collect();

    for (app_id, bytes) in app_dirs.shader_cache {
        if installed_set.contains(&app_id) {
            if bytes > 0 {
                let entry = per_game.entry(app_id).or_insert(PerGameStorageBreakdown {
                    app_id,
                    ..Default::default()
                });
                entry.shader_cache_bytes = entry.shader_cache_bytes.saturating_add(bytes);
            }
        } else {
            orphaned.orphaned_shader_apps.push(app_id);
            orphaned.orphaned_shader_bytes = orphaned.orphaned_shader_bytes.saturating_add(bytes);
        }
    }

    for (app_id, bytes) in app_dirs.compatdata {
        if installed_set.contains(&app_id) {
            if bytes > 0 {
                let entry = per_game.entry(app_id).or_insert(PerGameStorageBreakdown {
                    app_id,
                    ..Default::default()
                });
                entry.compatdata_bytes = entry.compatdata_bytes.saturating_add(bytes);
            }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AccountFileId(u64, [u8; 16]);

#[cfg(unix)]
fn account_identity(_: &Path, meta: &fs::Metadata) -> Option<AccountFileId> {
    use std::os::unix::fs::MetadataExt;
    let mut id = [0; 16];
    id[..8].copy_from_slice(&meta.ino().to_le_bytes());
    (meta.ino() != 0).then_some(AccountFileId(meta.dev(), id))
}

#[cfg(windows)]
fn account_identity(path: &Path, expected: &fs::Metadata) -> Option<AccountFileId> {
    use std::{ffi::c_void, os::windows::{fs::OpenOptionsExt, io::AsRawHandle}};
    #[repr(C)]
    struct FileIdInfo { volume: u64, file: [u8; 16] }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(file: *mut c_void, class: i32,
            info: *mut c_void, size: u32) -> i32;
    }
    // Read attributes only, no final reparse traversal, same object handle
    // supplies metadata and its stable filesystem identifier.
    let handle = fs::OpenOptions::new().access_mode(0x80).share_mode(0x7)
        .custom_flags(0x0220_0000).open(path).ok()?;
    let meta = handle.metadata().ok()?;
    if crate::is_symlink_or_reparse(&meta) || meta.is_file() != expected.is_file()
        || meta.is_dir() != expected.is_dir() || meta.len() != expected.len() {
        return None;
    }
    let mut info = FileIdInfo { volume: 0, file: [0; 16] };
    // SAFETY: valid metadata-only handle and writable ABI FILE_ID_INFO buffer.
    let ok = unsafe { GetFileInformationByHandleEx(handle.as_raw_handle(), 18,
        std::ptr::from_mut(&mut info).cast(), std::mem::size_of::<FileIdInfo>() as u32) };
    (ok != 0 && info.file != [0; 16]).then_some(AccountFileId(info.volume, info.file))
}

#[cfg(not(any(unix, windows)))]
fn account_identity(_: &Path, _: &fs::Metadata) -> Option<AccountFileId> { None }

#[derive(Debug)]
struct AccountingLedger {
    device: u64,
    files: std::collections::HashMap<AccountFileId, (usize, u64)>,
    totals: [u64; 5],
    complete: bool,
    duplicate: bool,
    // Retain the stricter pre-existing DLC evidence boundary even when
    // excluded links/staging are intentionally omitted from category counts.
    game_scope_complete: bool,
    // Residue (shadercache/compatdata) stays unverified if an excluded link,
    // staging entry, or walk error prevented inspecting either residue tree.
    residue_complete: bool,
}

impl AccountingLedger {
    fn new(device: u64) -> Self {
        Self { device, files: Default::default(), totals: [0; 5], complete: true,
            duplicate: false, game_scope_complete: true, residue_complete: true }
    }

    // Returns true only for the first accounted occurrence. A changed object
    // size or a shared cross-category object makes its category attribution
    // ambiguous instead of charging the same file twice.
    fn add(&mut self, id: AccountFileId, category: usize, bytes: u64) -> bool {
        if let Some(&prior) = self.files.get(&id) {
            self.duplicate = true;
            if prior != (category, bytes) { self.complete = false; }
            return false;
        }
        let Some(sum) = self.totals[category].checked_add(bytes) else {
            self.complete = false;
            return false;
        };
        if self.files.try_reserve(1).is_err() {
            self.complete = false;
            return false;
        }
        self.files.insert(id, (category, bytes));
        self.totals[category] = sum;
        true
    }

    /// Record an already-authorized media file (category 1) in the volume
    /// ledger. Same-category duplicates (e.g. a hardlink between a screenshot
    /// and a recording or `steamapps/music`) are counted once without marking
    /// game/auxiliary app attribution as aliased. Cross-category hardlinks or
    /// size mismatches invalidate classification (`complete = false`).
    fn add_media(&mut self, id: AccountFileId, bytes: u64) -> bool {
        if let Some(&prior) = self.files.get(&id) {
            if prior != (1, bytes) {
                self.complete = false;
            }
            return false;
        }
        let Some(sum) = self.totals[1].checked_add(bytes) else {
            self.complete = false;
            return false;
        };
        if self.files.try_reserve(1).is_err() {
            self.complete = false;
            return false;
        }
        self.files.insert(id, (1, bytes));
        self.totals[1] = sum;
        true
    }

    fn merge(&mut self, other: &Self) {
        self.complete &= other.complete;
        self.duplicate |= other.duplicate;
        self.game_scope_complete &= other.game_scope_complete;
        self.residue_complete &= other.residue_complete;
        for (&id, &(category, bytes)) in &other.files {
            self.add(id, category, bytes);
        }
    }

    fn categories(
        &self,
        capacity: VolumeCapacity,
        dlc: Option<u64>,
        media_state: VolumeMediaState,
    ) -> Option<VolumeCategoryTotals> {
        if !self.complete { return None; }
        let sum = self.totals.into_iter().try_fold(0u64, u64::checked_add)?;
        if sum > capacity.used()? { return None; }
        let [games, music, shaders, compatdata, workshop] = self.totals;
        Some(VolumeCategoryTotals {
            games,
            music,
            shaders,
            compatdata,
            workshop,
            dlc: (!self.duplicate && self.game_scope_complete)
                .then_some(dlc.filter(|&n| n <= games))
                .flatten(),
            media_state,
        })
    }
}

fn excluded_or_absent(path: &Path) -> bool {
    if !path.parent().is_some_and(is_real_dir) { return false; }
    match fs::symlink_metadata(path) {
        Ok(meta) => crate::is_symlink_or_reparse(&meta),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

fn allocation_is_ambiguous(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Logical bytes on a sparse/compressed file can exceed actual storage.
        // Retain the raw observation but do not paint it as a volume segment.
        meta.blocks().checked_mul(512).is_none_or(|allocated| allocated < meta.len())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & (0x200 | 0x800) != 0 // SPARSE_FILE | COMPRESSED
    }
    #[cfg(not(any(unix, windows)))]
    { true }
}

fn accounting_stage_name(name: &std::ffi::OsStr) -> bool {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    lower.ends_with(".sirpart") || lower.starts_with(".aurora-move-")
        || lower.starts_with(".aurora-restore-")
}

enum AccountObservation<'a> {
    File(&'a Path, u64),
    ChildDir(&'a Path),
}

// Classification observes logical completed payload sizes. Staging and
// excluded links remain in physical used space, not another game charge.
// The copy-preflight walk below keeps its stricter independent contract.
fn measure_accounted_files(root: &Path, category: usize, ledger: &mut AccountingLedger,
    mut observe: impl FnMut(&Path, u64)) -> u64 {
    measure_accounted_tree(root, category, ledger, |observation| {
        if let AccountObservation::File(path, bytes) = observation {
            observe(path, bytes);
        }
    })
}

fn measure_accounted_tree(root: &Path, category: usize, ledger: &mut AccountingLedger,
    mut observe: impl FnMut(AccountObservation<'_>)) -> u64 {
    let residue_category = matches!(category, 2 | 3);
    if !is_real_dir(root) {
        if !excluded_or_absent(root) {
            ledger.complete = false;
            if residue_category { ledger.residue_complete = false; }
        } else if residue_category && fs::symlink_metadata(root).is_ok() {
            // A symlink/reparse root at shadercache/compatdata is excluded from
            // byte totals, so residue under it cannot be confirmed empty.
            ledger.residue_complete = false;
        }
        if category == 0 { ledger.game_scope_complete = false; }
        return 0;
    }
    let initial = ledger.totals[category];
    let mut dirs = std::collections::HashSet::new();
    let mut stack = vec![(root.to_owned(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if !is_real_dir(&dir) {
            ledger.complete = false;
            if residue_category { ledger.residue_complete = false; }
            continue;
        }
        let Some(id) = fs::symlink_metadata(&dir).ok().and_then(|m| account_identity(&dir, &m)) else {
            ledger.complete = false;
            if residue_category { ledger.residue_complete = false; }
            continue;
        };
        if id.0 != ledger.device || !dirs.insert(id) {
            ledger.complete = false;
            if residue_category { ledger.residue_complete = false; }
            continue;
        }
        if depth == 1 {
            observe(AccountObservation::ChildDir(&dir));
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            ledger.complete = false;
            if residue_category { ledger.residue_complete = false; }
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                ledger.complete = false;
                if residue_category { ledger.residue_complete = false; }
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                ledger.complete = false;
                if residue_category { ledger.residue_complete = false; }
                continue;
            };
            if crate::is_symlink_or_reparse(&meta) || accounting_stage_name(&entry.file_name()) {
                if category == 0 { ledger.game_scope_complete = false; }
                if residue_category { ledger.residue_complete = false; }
                continue;
            }
            if meta.is_file() {
                let Some(id) = account_identity(&path, &meta) else {
                    ledger.complete = false;
                    if residue_category { ledger.residue_complete = false; }
                    continue;
                };
                if id.0 != ledger.device {
                    ledger.complete = false;
                    if residue_category { ledger.residue_complete = false; }
                    continue;
                }
                if allocation_is_ambiguous(&meta) {
                    ledger.complete = false;
                    if residue_category { ledger.residue_complete = false; }
                }
                if ledger.add(id, category, meta.len()) {
                    observe(AccountObservation::File(&path, meta.len()));
                }
            } else if meta.is_dir() && depth < MAX_DIR_WALK_DEPTH {
                stack.push((path, depth + 1));
            } else {
                ledger.complete = false;
                if residue_category { ledger.residue_complete = false; }
            }
        }
    }
    ledger.totals[category] - initial
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum AccountVolume {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Mount(String, u64, Option<u64>, PathBuf),
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    Device(u64),
}

struct AccountScan {
    detail: LibraryDetailedStorage,
    volume: AccountVolume,
    capacity: Option<VolumeCapacity>,
    ledger: AccountingLedger,
    root_id: AccountFileId,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    prior: crate::odin_storage::LibraryId,
}

impl AccountScan {
    fn still_current(&self) -> bool {
        let library = &self.detail.breakdown.library;
        let apps = library.join("steamapps");
        if !is_real_dir(&apps) || fs::symlink_metadata(&apps).ok()
            .and_then(|m| account_identity(&apps, &m)) != Some(self.root_id) {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if crate::odin_storage::LibraryId::for_launch(library).ok().as_ref() != Some(&self.prior) {
            return false;
        }
        true
    }
}

fn unavailable(library: &Path) -> LibraryDetailedStorage {
    LibraryDetailedStorage {
        breakdown: LibraryStorageBreakdown { library: library.to_owned(), ..Default::default() },
        ..Default::default()
    }
}

fn scan_account(library: &Path, installed: &[AppId]) -> Option<AccountScan> {
    read_library_snapshot(library, |apps| {
        let id = account_identity(apps, &fs::symlink_metadata(apps).ok()?)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let prior = crate::odin_storage::LibraryId::for_launch(library).ok()?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let volume = {
            let (boot, mount, unique, point) = prior.accounting_mount()?;
            AccountVolume::Mount(boot, mount, unique, point)
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let volume = AccountVolume::Device(id.0);
        let mut ledger = AccountingLedger::new(id.0);
        let detail = detailed_at(library, apps, installed, &mut ledger, None);
        let capacity = VolumeCapacity::probe(apps);
        if !is_real_dir(apps)
            || account_identity(apps, &fs::symlink_metadata(apps).ok()?)? != id {
            return None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if crate::odin_storage::LibraryId::for_launch(library).ok().as_ref() != Some(&prior) {
            return None;
        }
        Some(AccountScan { detail, volume, capacity, ledger, root_id: id,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prior })
    }).flatten()
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum VerifiedMediaInput<'a> {
    MusicOnly,
    Unverified,
    Verified(&'a [(AccountFileId, u64)]),
}

fn fold_volume<'a>(observations: impl IntoIterator<Item = (Option<VolumeCapacity>, &'a AccountingLedger, Option<u64>)>)
    -> (VolumeStorageUsage, bool)
{
    fold_volume_with_media(observations, VerifiedMediaInput::MusicOnly)
}

fn fold_volume_with_media<'a>(
    observations: impl IntoIterator<Item = (Option<VolumeCapacity>, &'a AccountingLedger, Option<u64>)>,
    media: VerifiedMediaInput<'_>,
) -> (VolumeStorageUsage, bool) {
    let mut merged = AccountingLedger::new(0);
    let mut capacity: Option<VolumeCapacity> = None;
    let mut capacity_valid = true;
    let mut dlc = Some(0u64);
    for (observed, ledger, observed_dlc) in observations {
        merged.merge(ledger);
        match (capacity, observed) {
            (_, None) => capacity_valid = false,
            (Some(old), Some(new)) if old.total != new.total => capacity_valid = false,
            (_, Some(new)) => capacity = VolumeCapacity::measured(new.total, new.available),
        }
        if observed.is_some() && capacity.is_none() { capacity_valid = false; }
        dlc = dlc.and_then(|n| n.checked_add(observed_dlc?));
    }
    let media_state = match media {
        VerifiedMediaInput::MusicOnly => VolumeMediaState::MusicOnly,
        VerifiedMediaInput::Unverified => VolumeMediaState::Unverified,
        VerifiedMediaInput::Verified(files) => {
            for &(id, bytes) in files {
                merged.add_media(id, bytes);
            }
            VolumeMediaState::Verified
        }
    };
    let capacity = capacity.filter(|_| capacity_valid);
    let categories = capacity.and_then(|cap| merged.categories(cap, dlc, media_state));
    (VolumeStorageUsage { capacity, categories }, categories.is_some() && !merged.duplicate)
}

enum VolumeMediaResolution {
    Verified(Vec<(AccountFileId, u64)>, Option<VolumeCapacity>),
    Unverified,
    StaleVolume,
}

fn verify_volume_media_files(
    volume: &AccountVolume,
    member_scans: &[&AccountScan],
    claims: &[&VolumeMediaClaim],
) -> VolumeMediaResolution {
    let mut verified = Vec::new();
    for claim in claims {
        let VolumeMediaClaim::Verified(files) = claim else {
            return VolumeMediaResolution::Unverified;
        };
        for file in files {
            let path = &file.path;
            if !path.is_absolute()
                || path.components().any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return VolumeMediaResolution::Unverified;
            }
            let Some(parent) = path.parent() else {
                return VolumeMediaResolution::Unverified;
            };
            if !is_real_dir(parent) {
                return VolumeMediaResolution::Unverified;
            }
            let Ok(meta) = fs::symlink_metadata(path) else {
                return VolumeMediaResolution::Unverified;
            };
            if crate::is_symlink_or_reparse(&meta)
                || !meta.is_file()
                || meta.len() != file.expected_bytes
                || allocation_is_ambiguous(&meta)
            {
                return VolumeMediaResolution::Unverified;
            }
            let Some(id) = account_identity(path, &meta) else {
                return VolumeMediaResolution::Unverified;
            };
            let on_same_volume = match volume {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                AccountVolume::Mount(boot, mount, unique, point) => {
                    crate::odin_storage::path_matches_accounting_mount(path, boot, *mount, *unique, point)
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                AccountVolume::Device(dev) => id.0 == *dev,
            };
            if !on_same_volume {
                return VolumeMediaResolution::Unverified;
            }
            let Ok(after) = fs::symlink_metadata(path) else {
                return VolumeMediaResolution::Unverified;
            };
            if crate::is_symlink_or_reparse(&after)
                || !after.is_file()
                || after.len() != file.expected_bytes
                || account_identity(path, &after) != Some(id)
            {
                return VolumeMediaResolution::Unverified;
            }
            verified.push((id, file.expected_bytes));
        }
    }
    let post_capacity = member_scans
        .first()
        .and_then(|scan| VolumeCapacity::probe(&scan.detail.breakdown.library.join("steamapps")));
    if !member_scans.iter().all(|scan| scan.still_current()) {
        return VolumeMediaResolution::StaleVolume;
    }
    VolumeMediaResolution::Verified(verified, post_capacity)
}

/// Scan roots together so a mount's capacity is not added for each library,
/// and hard-linked files in several roots are counted once in volume usage.
/// Per-root app metadata remains scoped to its original library.
pub fn libraries_accounted_storage(requests: &[(PathBuf, Vec<AppId>)]) -> StorageAccountingSnapshot {
    libraries_accounted_storage_with_media(requests, &[])
}

/// Same-pass volume accounting that also folds already-authorized owner media
/// files (screenshots and recordings, never background status/reserved budget)
/// once per real file into their matching live volume's Media category.
pub fn libraries_accounted_storage_with_media(
    requests: &[(PathBuf, Vec<AppId>)],
    media_requests: &[RootMediaRequest],
) -> StorageAccountingSnapshot {
    let mut scans = requests.iter().map(|(lib, apps)| scan_account(lib, apps)).collect::<Vec<_>>();
    let mut stale = std::collections::HashSet::new();
    for scan in &mut scans {
        if scan.as_ref().is_some_and(|s| !s.still_current()) {
            stale.insert(scan.as_ref().unwrap().volume.clone());
            *scan = None;
        }
    }
    let mut root_id_counts = std::collections::HashMap::<AccountFileId, usize>::new();
    for scan in scans.iter().flatten() {
        *root_id_counts.entry(scan.root_id).or_insert(0) += 1;
    }
    let mut groups = std::collections::HashMap::<AccountVolume, Vec<usize>>::new();
    for (i, scan) in scans.iter().enumerate() {
        if let Some(scan) = scan { groups.entry(scan.volume.clone()).or_default().push(i); }
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    groups.sort_unstable_by_key(|members| members[0]);
    let mut volumes = Vec::new();
    for members in groups {
        let volume_key = scans[members[0]].as_ref().unwrap().volume.clone();
        let member_scans: Vec<&AccountScan> = members.iter().map(|&i| scans[i].as_ref().unwrap()).collect();
        let matching_claims: Vec<&VolumeMediaClaim> = media_requests
            .iter()
            .filter(|req| members.iter().any(|&i| requests[i].0 == req.root))
            .map(|req| &req.claim)
            .collect();
        let mut verified_files = Vec::new();
        let mut post_capacity: Option<VolumeCapacity> = None;
        let mut media_stale = false;
        let media_input = if matching_claims.is_empty() {
            VerifiedMediaInput::MusicOnly
        } else {
            match verify_volume_media_files(&volume_key, &member_scans, &matching_claims) {
                VolumeMediaResolution::Verified(files, Some(cap)) => {
                    verified_files = files;
                    post_capacity = Some(cap);
                    VerifiedMediaInput::Verified(&verified_files)
                }
                VolumeMediaResolution::Verified(_, None) | VolumeMediaResolution::Unverified => {
                    VerifiedMediaInput::Unverified
                }
                VolumeMediaResolution::StaleVolume => {
                    media_stale = true;
                    VerifiedMediaInput::Unverified
                }
            }
        };
        let mut observations: Vec<(Option<VolumeCapacity>, &AccountingLedger, Option<u64>)> = member_scans
            .iter()
            .map(|scan| (scan.capacity, &scan.ledger, scan.detail.breakdown.dlc_bytes))
            .collect();
        let empty_ledger = AccountingLedger::new(0);
        if let Some(cap) = post_capacity {
            // Reconcile media files against the live post-media capacity of
            // the same mount without adding any files or altering DLC proof.
            observations.push((Some(cap), &empty_ledger, Some(0)));
        }
        let (mut usage, mut app_usage_complete) = fold_volume_with_media(observations, media_input);
        if stale.contains(&volume_key) || media_stale {
            usage.categories = None;
            app_usage_complete = false;
        }
        // An empty or staging-only alias may not set the file ledger's
        // duplicate bit. Its shared directory identity still makes per-root
        // app attribution ambiguous, without invalidating volume capacity.
        if member_scans.iter().any(|scan| root_id_counts.get(&scan.root_id) != Some(&1)) {
            app_usage_complete = false;
        }
        let roots = members.iter().map(|&i| requests[i].0.clone()).collect();
        // Legacy consumers use Some(free) as the gate for ALL classifications
        // and cannot express a partial result. Fail closed rather than claim
        // completeness. Only one root gets the capacity sentinel; the actual
        // independent capacity is preserved in the volume receipt above.
        for (position, &i) in members.iter().enumerate() {
            let scan = scans[i].as_mut().unwrap();
            scan.detail.breakdown.free_space_bytes =
                if position == 0 && app_usage_complete { usage.capacity.map(|c| c.available) } else { None };
            let residue_verified = app_usage_complete
                && scan.ledger.complete
                && scan.ledger.residue_complete
                && !scan.ledger.duplicate
                && root_id_counts.get(&scan.root_id) == Some(&1);
            scan.detail.orphaned.evidence = if !residue_verified {
                OrphanedStorageEvidence::Unverified
            } else if scan.detail.orphaned.total_dirs() == 0 {
                OrphanedStorageEvidence::ConfirmedEmpty
            } else {
                OrphanedStorageEvidence::Confirmed
            };
        }
        volumes.push(VolumeAccountSnapshot { roots, usage, app_usage_complete });
    }
    let libraries = scans.into_iter().zip(requests).map(|(scan, (lib, _))|
        scan.map(|s| s.detail).unwrap_or_else(|| unavailable(lib))).collect();
    StorageAccountingSnapshot { libraries, volumes }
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

    fn synthetic_id(device: u64, file: u8) -> AccountFileId {
        AccountFileId(device, [file; 16])
    }

    #[test]
    fn w52_volume_capacity_is_checked_and_never_borrows_a_file_total() {
        assert!(VolumeCapacity::measured(0, 0).is_none());
        assert!(VolumeCapacity::measured(10, 11).is_none());
        let full = VolumeCapacity::measured(100, 0).unwrap();
        assert_eq!(full.used(), Some(100));
        assert_eq!(full.fraction(100), Some(1.0));
        assert_eq!(full.fraction(101), None);
        let partial = VolumeCapacity::measured(100, 25).unwrap();
        assert_eq!(partial.used(), Some(75));
        assert_eq!(VolumeCapacity { total: 0, available: 0 }.used(), None);
    }

    #[test]
    fn w52_portable_volume_capacity_preserves_serde_shape_and_u64_limits() {
        let full = VolumeCapacity::measured(u64::MAX, 0).unwrap();
        let encoded = serde_json::to_value(full).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({ "total": u64::MAX, "available": 0 })
        );
        let decoded: VolumeCapacity = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, full);
        assert_eq!(decoded.used(), Some(u64::MAX));
        assert_eq!(decoded.fraction(0), Some(0.0));
        assert_eq!(decoded.fraction(u64::MAX), Some(1.0));
        assert_eq!(VolumeCapacity::measured(u64::MAX, u64::MAX).unwrap().used(), Some(0));
        let invalid: VolumeCapacity = serde_json::from_value(
            serde_json::json!({ "total": 9, "available": 10 }),
        )
        .unwrap();
        assert_eq!(invalid.used(), None);
        assert_eq!(invalid.fraction(0), None);
    }

    #[test]
    fn w52_same_volume_counts_shared_payload_once_and_capacity_once() {
        let mut one = AccountingLedger::new(7);
        let mut two = AccountingLedger::new(8); // same proven mount, another subvolume
        assert!(one.add(synthetic_id(7, 1), 0, 40));
        assert!(!one.add(synthetic_id(7, 1), 0, 40)); // another hard link
        assert!(one.add(synthetic_id(7, 2), 2, 10));
        assert!(two.add(synthetic_id(7, 1), 0, 40)); // another library alias
        assert!(two.add(synthetic_id(8, 1), 4, 15)); // equal inode on other dev is not same object
        let a = VolumeCapacity::measured(200, 100);
        let b = VolumeCapacity::measured(200, 90);
        let (usage, apps_known) = fold_volume([(a, &one, Some(5)), (b, &two, Some(2))]);
        assert_eq!(usage.capacity, b); // latest same-mount observation, never 400/190
        let categories = usage.categories.unwrap();
        assert_eq!((categories.games, categories.shaders, categories.workshop), (40, 10, 15));
        assert_eq!(categories.dlc, None); // shared object cannot attest separate ownership
        assert!(!apps_known);
        assert_eq!(usage.category_fraction(40), Some(0.2));
    }

    #[test]
    fn w52_accounting_unknown_is_not_zero_or_saturated() {
        let good = VolumeCapacity::measured(100, 20);
        let mut incomplete = AccountingLedger::new(1);
        assert!(incomplete.add(synthetic_id(1, 1), 0, 20));
        incomplete.complete = false; // partial read
        let (usage, known) = fold_volume([(good, &incomplete, Some(0))]);
        assert_eq!(usage.capacity, good); // independent known capacity
        assert_eq!(usage.categories, None);
        assert!(!known);
        assert_eq!(usage.category_fraction(20), None);
        let mut cross = AccountingLedger::new(1);
        assert!(cross.add(synthetic_id(1, 1), 0, 20));
        assert!(!cross.add(synthetic_id(1, 1), 3, 20)); // category ownership ambiguous
        assert!(fold_volume([(good, &cross, None)]).0.categories.is_none());
        let mut huge = AccountingLedger::new(1);
        assert!(huge.add(synthetic_id(1, 2), 0, u64::MAX));
        assert!(!huge.add(synthetic_id(1, 3), 0, 1)); // overflow, not MAX usage
        assert!(fold_volume([(good, &huge, None)]).0.categories.is_none());
        let mut over = AccountingLedger::new(1);
        assert!(over.add(synthetic_id(1, 4), 0, 81)); // cannot fit observed occupied bytes
        assert!(fold_volume([(good, &over, None)]).0.categories.is_none());
        assert!(fold_volume([(good, &over, None), (VolumeCapacity::measured(101, 20), &over, None)]).0.capacity.is_none());
        assert!(fold_volume([(None, &over, None)]).0.capacity.is_none());
        assert!(VolumeCapacity::measured(0, 0).is_none());
        let legacy = LibraryStorageBreakdown { games_bytes: u64::MAX, workshop_bytes: 1, free_space_bytes: Some(1), ..Default::default() };
        assert_eq!(legacy.checked_used_bytes(), None);
        assert_eq!(legacy.checked_accounted_fraction(1), None);
    }

    #[test]
    fn w52_staging_names_are_not_installed_categories() {
        for name in ["payload.sirpart", "payload.SIRPART", ".aurora-move-620-123", ".aurora-restore-620-123"] {
            assert!(accounting_stage_name(std::ffi::OsStr::new(name)));
        }
        for name in ["payload", ".hidden", "sirpart.readme", "save.aurora-move-620"] {
            assert!(!accounting_stage_name(std::ffi::OsStr::new(name)));
        }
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
        assert_eq!(detailed.orphaned.evidence(), OrphanedStorageEvidence::Confirmed);

        // Confirmed empty residue is distinct from unverified/unavailable scans.
        let clean = tmp.path().join("LibClean");
        write_bytes(&clean.join("steamapps/common/GameA/main.bin"), 64);
        write_bytes(&clean.join("steamapps/shadercache/100/live.foz"), 32);
        let clean_detailed = library_detailed_storage(&clean, &[100]);
        assert_eq!(clean_detailed.orphaned.total_dirs(), 0);
        assert_eq!(clean_detailed.orphaned.total_bytes(), 0);
        assert_eq!(clean_detailed.orphaned.evidence(), OrphanedStorageEvidence::ConfirmedEmpty);

        // Empty and zero-byte orphaned shader/compat directories still preserve
        // real directory counts and per-source classification.
        let zero_lib = tmp.path().join("LibZeroOrphans");
        let zero_apps = zero_lib.join("steamapps");
        fs::create_dir_all(zero_apps.join("shadercache/501")).unwrap();
        write_bytes(&zero_apps.join("shadercache/502/empty.foz"), 0);
        fs::create_dir_all(zero_apps.join("compatdata/601/pfx")).unwrap();
        write_bytes(&zero_apps.join("compatdata/100/pfx/zero.reg"), 0);
        let zero_detailed = library_detailed_storage(&zero_lib, &[100]);
        assert!(zero_detailed.per_game.is_empty());
        assert_eq!(zero_detailed.orphaned.orphaned_shader_apps, vec![501, 502]);
        assert_eq!(zero_detailed.orphaned.orphaned_shader_bytes, 0);
        assert_eq!(zero_detailed.orphaned.orphaned_compat_apps, vec![601]);
        assert_eq!(zero_detailed.orphaned.orphaned_compat_bytes, 0);
        assert_eq!(zero_detailed.orphaned.total_bytes(), 0);
        assert_eq!(zero_detailed.orphaned.total_dirs(), 3);
        assert_eq!(zero_detailed.orphaned.evidence(), OrphanedStorageEvidence::Confirmed);

        // Missing/unmounted library and depth-exceeded incomplete scans stay Unverified.
        let missing = library_detailed_storage(&tmp.path().join("MissingLib"), &[100]);
        assert_eq!(missing.orphaned.evidence(), OrphanedStorageEvidence::Unverified);
        let incomplete = tmp.path().join("LibIncomplete");
        let mut deep = incomplete.join("steamapps/shadercache/777");
        for _ in 0..=MAX_DIR_WALK_DEPTH {
            deep.push("d");
        }
        write_bytes(&deep.join("truncated.foz"), 16);
        let incomplete_detailed = library_detailed_storage(&incomplete, &[100]);
        assert_eq!(incomplete_detailed.orphaned.evidence(), OrphanedStorageEvidence::Unverified);

        // Aliased library requests targeting the same steamapps root cannot
        // certify residue as confirmed empty or confirmed residue.
        let aliased = libraries_accounted_storage(&[
            (zero_lib.clone(), vec![100]),
            (zero_lib.clone(), vec![501, 502, 601]),
        ]);
        assert_eq!(aliased.libraries.len(), 2);
        assert!(aliased
            .libraries
            .iter()
            .all(|item| item.orphaned.evidence() == OrphanedStorageEvidence::Unverified));

        // Hard-linked duplicate payload across roots marks residue Unverified
        // rather than reporting an ambiguous partial count as confirmed.
        let dup_a = tmp.path().join("LibHardlinkA");
        let dup_b = tmp.path().join("LibHardlinkB");
        let src_file = dup_a.join("steamapps/shadercache/801/shared.foz");
        let dst_file = dup_b.join("steamapps/shadercache/802/shared.foz");
        write_bytes(&src_file, 64);
        fs::create_dir_all(dst_file.parent().unwrap()).unwrap();
        if fs::hard_link(&src_file, &dst_file).is_ok() {
            let shared = libraries_accounted_storage(&[
                (dup_a.clone(), vec![100]),
                (dup_b.clone(), vec![100]),
            ]);
            assert_eq!(shared.libraries.len(), 2);
            assert!(shared
                .libraries
                .iter()
                .all(|item| item.orphaned.evidence() == OrphanedStorageEvidence::Unverified));
        }

        // Distinct non-aliased libraries in one batch keep their residue
        // evidence strictly per-root without borrowing sibling entries.
        let separated = libraries_accounted_storage(&[
            (clean.clone(), vec![100]),
            (zero_lib.clone(), vec![100]),
        ]);
        assert_eq!(separated.libraries.len(), 2);
        assert_eq!(separated.libraries[0].orphaned.evidence(), OrphanedStorageEvidence::ConfirmedEmpty);
        assert_eq!(separated.libraries[0].orphaned.total_dirs(), 0);
        assert_eq!(separated.libraries[1].orphaned.evidence(), OrphanedStorageEvidence::Confirmed);
        assert_eq!(separated.libraries[1].orphaned.total_dirs(), 3);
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


    #[test]
    fn m46r_duplicate_empty_root_never_attests_per_app_readout() {
        let tmp = TempDir::new("duplicate-empty-root");
        let library = tmp.path().join("Library");
        let apps = library.join("steamapps");
        fs::create_dir_all(apps.join("shadercache/840")).unwrap();
        write_bytes(&apps.join("downloading/840/staging.bin"), 8192);

        let duplicated =
            libraries_accounted_storage(&[(library.clone(), vec![840]), (library.clone(), vec![])]);
        assert_eq!(duplicated.volumes.len(), 1);
        let volume = &duplicated.volumes[0];
        assert!(volume.usage.capacity.is_some());
        assert_eq!(volume.usage.categories.unwrap().games, 0);
        assert!(!volume.app_usage_complete, "aliased root must not attest independent app results just because it has zero counted files");
        assert_eq!(duplicated.libraries.len(), 2);
        for detail in &duplicated.libraries {
            assert_eq!(detail.breakdown.free_space_bytes, None);
            assert_eq!(detail.orphaned.evidence(), OrphanedStorageEvidence::Unverified);
        }

        let recovered = libraries_accounted_storage(&[(library, vec![840])]);
        assert!(recovered.volumes[0].app_usage_complete);
        assert!(recovered.libraries[0].breakdown.free_space_bytes.is_some());
        assert_eq!(recovered.libraries[0].orphaned.evidence(), OrphanedStorageEvidence::ConfirmedEmpty);
    }

    #[test]
    fn m46r_install_payload_and_parallel_staging_never_double_charge_volume() {
        let tmp = TempDir::new("same-app-install-and-downloading");
        let library = tmp.path().join("Library");
        let apps = library.join("steamapps");
        write_bytes(&apps.join("common/Game/payload.bin"), 2048);
        write_bytes(&apps.join("downloading/840/payload.bin"), 8192);
        write_bytes(&apps.join("common/Game/resume.SIRPART"), 3072);
        write_bytes(&apps.join("common/.aurora-restore-840-1/pending.bin"), 4096);
        write_bytes(&apps.join("workshop/downloads/840/staging.pak"), 512);
        write_bytes(&apps.join("workshop/content/840/installed.pak"), 256);
        write_bytes(&apps.join("shadercache/840/pipeline.bin"), 128);

        let read = || libraries_accounted_storage(&[(library.clone(), vec![840])]);
        let during = read();
        let cats = during.volumes[0].usage.categories.expect("one authoritative volume category receipt");
        assert_eq!((cats.games, cats.workshop, cats.shaders), (2048, 256, 128));
        assert_eq!(during.libraries[0].breakdown.checked_used_bytes(), Some(2432));
        assert_eq!(during.libraries[0].per_game[&840].workshop_bytes, 256);
        fs::remove_file(apps.join("downloading/840/payload.bin")).unwrap();
        fs::remove_file(apps.join("common/Game/resume.SIRPART")).unwrap();
        let cancelled = read();
        assert_eq!(cancelled.volumes[0].usage.categories.unwrap(), cats);
        assert_eq!(cancelled.libraries[0].breakdown.checked_used_bytes(), Some(2432));
    }

    #[test]
    fn m46r_cross_category_overflow_and_unknown_capacity_do_not_guess_totals() {
        let mut games = AccountingLedger::new(1);
        let mut workshop = AccountingLedger::new(1);
        assert!(games.add(synthetic_id(1, 1), 0, u64::MAX));
        assert!(workshop.add(synthetic_id(1, 2), 4, 1));
        let full = VolumeCapacity::measured(u64::MAX, 0);
        let (large, complete) = fold_volume([(full, &games, None)]);
        assert!(complete);
        assert_eq!(large.categories.unwrap().games, u64::MAX);
        assert_eq!(large.category_fraction(u64::MAX), Some(1.0));

        let (overflow, complete) = fold_volume([(full, &games, None), (full, &workshop, None)]);
        assert!(!complete);
        assert_eq!(overflow.capacity, full);
        assert_eq!(overflow.categories, None);
        assert_eq!(overflow.category_fraction(1), None);

        for observations in [
            [(full, &games, None), (None, &workshop, None)],
            [(None, &workshop, None), (full, &games, None)],
        ] {
            let (unknown, complete) = fold_volume(observations);
            assert_eq!(unknown, VolumeStorageUsage::default());
            assert!(!complete);
        }
    }

    #[test]
    fn w53_same_volume_multiple_libraries_and_removed_root_accounting() {
        let tmp = TempDir::new("w53-same-vol-multi-lib");
        let lib_a = tmp.path().join("LibA");
        let lib_b = tmp.path().join("LibB");
        let removed = tmp.path().join("RemovedSD");

        write_bytes(&lib_a.join("steamapps/common/GameA/main.pak"), 2048);
        // Leftover staging directory from an interrupted/cancelled move must
        // not inflate installed game category totals.
        write_bytes(&lib_a.join("steamapps/common/.aurora-move-100-1/partial.pak"), 4096);
        write_bytes(&lib_b.join("steamapps/common/GameB/main.pak"), 1024);

        let snap = libraries_accounted_storage(&[
            (lib_a.clone(), vec![100]),
            (lib_b.clone(), vec![200]),
            (removed.clone(), vec![300]),
        ]);

        assert_eq!(snap.libraries.len(), 3);
        assert_eq!(snap.volumes.len(), 1, "two libraries on one volume share a single capacity receipt");
        assert_eq!(snap.volumes[0].roots, vec![lib_a.clone(), lib_b.clone()]);
        assert!(snap.volumes[0].usage.capacity.is_some());
        let cats = snap.volumes[0].usage.categories.expect("complete volume categories");
        assert_eq!(cats.games, 2048 + 1024);
        assert_eq!(cats.dlc, None);

        // Only the first root carries the legacy free_space_bytes sentinel so
        // callers never sum one volume's free space twice; removed root has none.
        assert_eq!(snap.libraries[0].breakdown.games_bytes, 2048);
        assert_eq!(snap.libraries[1].breakdown.games_bytes, 1024);
        assert!(snap.libraries[0].breakdown.free_space_bytes.is_some());
        assert_eq!(snap.libraries[1].breakdown.free_space_bytes, None);
        assert_eq!(snap.libraries[2].breakdown.used_bytes(), 0);
        assert_eq!(snap.libraries[2].breakdown.free_space_bytes, None);
    }

    #[test]
    fn w53_cancelled_move_file_count_change_and_post_publish_residue_do_not_pass() {
        let tmp = TempDir::new("w53-cancel-file-count");
        let src = tmp.path().join("SrcLib");
        let dst = tmp.path().join("DstLib");
        fs::create_dir_all(dst.join("steamapps/common")).unwrap();

        let game = sample_game(&src, 901, 0);
        write_bytes(&game.install_dir.join("part1.bin"), 1024);
        write_bytes(&game.install_dir.join("part2.bin"), 1024);

        let margin = 1024;
        let probe = TargetLibraryProbe {
            mounted: true,
            writable: true,
            free_space_bytes: Some(4096),
        };
        let before = preflight_move_game_with_probe(&game, &dst, &[], margin, probe).unwrap();
        assert_eq!((before.game_bytes, before.required_bytes), (2048, 3072));

        // After cancellation, the source file count/size grows while manifest size
        // is still 0: preflight must re-measure and reject insufficient space.
        write_bytes(&game.install_dir.join("part3.bin"), 1024);
        write_bytes(&game.install_dir.join("part4.bin"), 1024);
        assert_eq!(
            preflight_move_game_with_probe(&game, &dst, &[], margin, probe).unwrap_err(),
            MovePreflightError::InsufficientSpace {
                required_bytes: 5120,
                margin_bytes: margin,
                available_bytes: 4096,
            }
        );

        // Post-publish cancellation (CopiedSourceRetained) leaves destination
        // folder/manifest present: destination vacancy check must fail closed.
        let leftover_dir = dst.join("steamapps/common/TestGame");
        write_bytes(&leftover_dir.join("part1.bin"), 1024);
        assert_eq!(
            check_destination_vacant(&game, &dst).unwrap_err(),
            MovePreflightError::DestinationOccupied(leftover_dir)
        );

        // Same-mount multi-library reserve still rejects 0 or short headroom and
        // unmounted source.
        let reserve = 16 * 1024 * 1024;
        assert!(matches!(
            preflight_requirement(
                &game,
                &dst,
                &[],
                DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
                TargetLibraryProbe { mounted: true, writable: true, free_space_bytes: Some(reserve - 1) },
                Some(reserve),
            ),
            Err(MovePreflightError::InsufficientSpace { required_bytes, available_bytes, .. })
                if required_bytes == reserve && available_bytes == reserve - 1
        ));
        assert!(matches!(
            check_move_source(
                &src,
                TargetLibraryProbe { mounted: false, writable: false, free_space_bytes: None }
            ),
            Err(MovePreflightError::SourceUnavailable(_))
        ));
    }

    #[test]
    fn m48z_moved_manifest_only_residue_does_not_charge_the_source_library() {
        let tmp = TempDir::new("m48z-moved-manifest");
        let src = tmp.path().join("source");
        let dst = tmp.path().join("destination");
        let src_apps = src.join("steamapps");
        let dst_apps = dst.join("steamapps");
        let manifest = br#""AppState" { "appid" "840" "installdir" "MovedGame" "SizeOnDisk" "900" "StateFlags" "4" "InstalledDepots" { "841" { "manifest" "1" "size" "900" } } }"#;
        fs::create_dir_all(&src_apps).unwrap();
        fs::create_dir_all(&dst_apps).unwrap();
        let source_manifest = src_apps.join("appmanifest_840.acf");
        fs::write(&source_manifest, manifest).unwrap();
        fs::write(dst_apps.join("appmanifest_840.acf"), manifest).unwrap();
        write_bytes(&src_apps.join("common/Unrelated/payload"), 37);
        write_bytes(&src_apps.join("shadercache/840/residual"), 11);
        write_bytes(&dst_apps.join("common/MovedGame/payload"), 53);
        write_bytes(&dst_apps.join("shadercache/840/installed"), 19);

        // The caller supplies the confirmed installed IDs per root, not every
        // manifest filename. The real scan must not turn the leftover ACF
        // (or its declared size) into source-library bytes/ownership.
        let root_device = |apps: &Path| {
            account_identity(apps, &fs::symlink_metadata(apps).unwrap()).unwrap().0
        };
        let device = root_device(&src_apps);
        assert_eq!(root_device(&dst_apps), device);
        let mut a = AccountingLedger::new(device);
        let mut b = AccountingLedger::new(device);
        let source = detailed_at(&src, &src_apps, &[], &mut a, None);
        let destination = detailed_at(&dst, &dst_apps, &[840], &mut b, None);
        assert_eq!(source.breakdown.checked_used_bytes(), Some(37 + 11));
        assert_eq!(source.orphaned.orphaned_shader_apps, [840]);
        assert_eq!(source.orphaned.orphaned_shader_bytes, 11);
        assert!(!source.per_game.contains_key(&840));
        assert_eq!(destination.breakdown.checked_used_bytes(), Some(53 + 19));
        assert_eq!(destination.per_game[&840].shader_cache_bytes, 19);
        assert!(destination.orphaned.orphaned_shader_apps.is_empty());

        let cap = VolumeCapacity::measured(256, 136);
        let (usage, complete) = fold_volume([(cap, &a, None), (cap, &b, None)]);
        assert!(complete);
        assert_eq!(usage.capacity, cap);
        let categories = usage.categories.unwrap();
        assert_eq!((categories.games, categories.shaders), (90, 30));
        assert_eq!(usage.category_fraction(90), Some(90.0 / 256.0));
        assert_eq!(usage.category_fraction(121), None);
        // A return move still cannot publish over that same manifest-only residue.
        let mut moved = sample_game(&dst, 840, 53);
        moved.install_dir = dst_apps.join("common/MovedGame");
        assert_eq!(
            check_destination_vacant(&moved, &src),
            Err(MovePreflightError::DestinationOccupied(source_manifest.clone())),
        );
        assert_eq!(fs::read(&source_manifest).unwrap().as_slice(), &manifest[..]);
        assert_eq!(fs::metadata(dst_apps.join("common/MovedGame/payload")).unwrap().len(), 53);
    }

    #[test]
    fn m48z_same_volume_deduplicates_before_overflow_and_never_guesses_progress() {
        let mut first = AccountingLedger::new(7);
        let mut alias = AccountingLedger::new(7);
        let mut extra = AccountingLedger::new(7);
        let mut shaders = AccountingLedger::new(7);
        let shared = synthetic_id(7, 1);
        assert!(first.add(shared, 0, u64::MAX - 1));
        assert!(alias.add(shared, 0, u64::MAX - 1));
        assert!(extra.add(synthetic_id(7, 2), 0, 2));
        assert!(shaders.add(synthetic_id(7, 3), 2, 1));
        let full = VolumeCapacity::measured(u64::MAX, 0);
        let reserved = VolumeCapacity::measured(u64::MAX, 1);

        // Both roots independently see the same object. Deduplicate before
        // addition; no per-app ownership attestation survives the alias.
        let (known, complete) = fold_volume([(full, &first, None), (reserved, &alias, None)]);
        assert!(!complete);
        assert_eq!(known.capacity, reserved);
        assert_eq!(known.categories.unwrap().games, u64::MAX - 1);
        let fraction = known.category_fraction(u64::MAX - 1).unwrap();
        assert!((0.0..=1.0).contains(&fraction));
        assert_eq!(known.category_fraction(u64::MAX), None);

        // One distinct byte fits in the full observation, but cannot fit in
        // physical used space after the later observation reports one free.
        let (exact, complete) = fold_volume([(full, &first, None), (full, &shaders, None)]);
        assert!(complete);
        assert_eq!(exact.category_fraction(u64::MAX), Some(1.0));
        for observations in [
            [(full, &first, None), (full, &extra, None)],
            [(full, &extra, None), (full, &first, None)],
            [(full, &first, None), (reserved, &shaders, None)],
        ] {
            let (usage, complete) = fold_volume(observations);
            assert!(!complete);
            assert!(usage.capacity.is_some());
            assert_eq!(usage.categories, None);
            assert_eq!(usage.category_fraction(0), None);
        }
        for observations in [
            [(full, &first, None), (None, &alias, None)],
            [(None, &alias, None), (full, &first, None)],
        ] {
            let (usage, complete) = fold_volume(observations);
            assert!(!complete);
            assert_eq!(usage, VolumeStorageUsage::default());
            assert_eq!(usage.category_fraction(0), None);
        }
    }
}
