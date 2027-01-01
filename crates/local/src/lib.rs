//! Everything that touches the local Steam installation on disk.
//!
//! We never modify Steam's files. Actions such as launching or installing are
//! handed to the official client through `steam://` URLs.

pub mod shortcuts;
pub mod manage;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod odin_storage;
// The report outcome is also used by the portable client receipt reducer.
// Native review/target helpers retain their own platform gates.
pub mod odin_verify;
pub mod servers;

pub mod compat;
pub mod notes;
pub mod soundtrack;
pub mod steam_settings;
pub mod storage_breakdown;
pub mod media_manager;
pub mod storage_ops;

use model::{AppId, InstallState, InstalledGame, LocalAccount};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Steam installation not found")]
    NotFound,
    #[error("io error reading {0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("could not parse {0}: {1}")]
    Parse(PathBuf, vdf::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Steam installs soundtracks as music apps under `steamapps/music`, next to
/// the same `appmanifest_<appid>.acf` as games. They are content, not games.
pub const MUSIC_KIND: &str = "music";

/// Where a scanned install actually lives decides its kind. Soundtracks have
/// no `kind` field in `InstalledGame` (the app manifest has none either), so
/// the real content directory is the durable record.
fn music_install_dir(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else { return false };
    parent.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(MUSIC_KIND))
        && parent
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("steamapps"))
}

pub fn is_soundtrack(game: &InstalledGame) -> bool {
    music_install_dir(&game.install_dir)
}

pub fn install_kind(game: &InstalledGame) -> &'static str {
    if is_soundtrack(game) { MUSIC_KIND } else { "game" }
}

/// True when a PICS app kind names a Steam soundtrack.
pub fn is_music_kind(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(MUSIC_KIND)
}

/// App-level soundtrack classification. A PICS `kind == music` wins even when
/// the manifest row fell back to `common`; conversely, any known copy under
/// `steamapps/music` is a fallback for offline scans without PICS metadata.
pub fn app_is_soundtrack(owned_kind: Option<&str>, any_music_copy: bool) -> bool {
    owned_kind.is_some_and(is_music_kind) || any_music_copy
}

/// Actual audio directory for an app. A manifest whose `installdir` collided
/// with a game (or whose `music` folder was missing at scan time) falls back to
/// `common`; for an owned music app, resolve the sibling
/// `steamapps/music/<folder>` only when it really exists. A common-only
/// directory is never treated as downloaded audio.
pub fn music_content_dir(game: &InstalledGame, owned_music: bool) -> Option<PathBuf> {
    if is_soundtrack(game) {
        return game.install_dir.is_dir().then(|| game.install_dir.clone());
    }
    if !owned_music {
        return None;
    }
    let folder = game.install_dir.file_name()?;
    let candidate = game.library.join("steamapps").join(MUSIC_KIND).join(folder);
    candidate.is_dir().then_some(candidate)
}

/// What the local scan found, keeping installed games and soundtracks apart.
/// Sizes come from each row's real content directory (`common` or `music`).
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct ContentSummary {
    pub games: usize,
    pub soundtracks: usize,
    pub game_bytes: u64,
    pub soundtrack_bytes: u64,
}

impl ContentSummary {
    pub fn total(&self) -> usize {
        self.games + self.soundtracks
    }

    pub fn bytes(&self) -> u64 {
        self.game_bytes.saturating_add(self.soundtrack_bytes)
    }
}

pub fn summarize_installed_with<'a>(
    games: impl IntoIterator<Item = &'a InstalledGame>,
    is_soundtrack: impl Fn(&InstalledGame) -> bool,
) -> ContentSummary {
    let mut summary = ContentSummary::default();
    for game in games {
        if is_soundtrack(game) {
            summary.soundtracks += 1;
            summary.soundtrack_bytes = summary.soundtrack_bytes.saturating_add(game.size_on_disk);
        } else {
            summary.games += 1;
            summary.game_bytes = summary.game_bytes.saturating_add(game.size_on_disk);
        }
    }
    summary
}

pub fn summarize_installed<'a>(games: impl IntoIterator<Item = &'a InstalledGame>) -> ContentSummary {
    summarize_installed_with(games, is_soundtrack)
}

/// Device-wide manifest observation, not personal play history. Preserve the
/// exact copy identity so storage consumers need not infer another user's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLastPlayed {
    pub app_id: AppId,
    pub library: PathBuf,
    pub install_dir: PathBuf,
    pub unix_seconds: u64,
}

/// Minimal read-only storage projection for a verified installed Steam tool or
/// runtime (e.g. Steamworks Common Redistributables, Steam Linux Runtime,
/// Proton). Never mixed into `games` or `installations`, and never confers
/// Launch/Manage/Move/Uninstall authority.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageRuntimeEntry {
    pub app_id: AppId,
    pub name: String,
    pub library: PathBuf,
    pub install_dir: PathBuf,
    pub size_on_disk: u64,
}

/// Reconcile a published inventory's paired volume proof and batch generation
/// against the latest discovery volume cache.
///
/// Neither a missing paired proof, a newer global cache published ahead of
/// inventory delivery, nor an out-of-order stale inventory arriving after a
/// newer volume publication may pair one volume's rows with another volume's
/// identity. A live cache error (e.g. dropped or read-only drive) takes
/// precedence over an older `Ok` paired proof.
pub fn reconcile_published_volume_with_generation<V: PartialEq, E: Copy>(
    paired: std::result::Result<V, E>,
    inventory_gen: u64,
    live: std::result::Result<V, E>,
    published_gen: u64,
    changed: E,
    unknown: E,
) -> std::result::Result<V, E> {
    if inventory_gen == 0 {
        return match (paired, live) {
            (_, Err(err)) => Err(err),
            (Err(err), _) => Err(err),
            (Ok(_), Ok(_)) => Err(unknown),
        };
    }
    match (paired, live) {
        (Ok(inventory_vol), Ok(live_vol)) => {
            if published_gen != 0 && inventory_gen < published_gen {
                return Err(changed);
            }
            if inventory_vol == live_vol {
                Ok(inventory_vol)
            } else {
                Err(changed)
            }
        }
        (Ok(_), Err(err)) => Err(err),
        (Err(err), _) => Err(err),
    }
}

/// Snapshot of everything we know about the local install.
#[derive(Debug, Clone, Default)]
pub struct LocalState {
    pub steam_root: PathBuf,
    pub libraries: Vec<PathBuf>,
    /// Installed copies with personal timing fields from the selected localconfig only.
    pub games: Vec<InstalledGame>,
    /// Raw device manifest times, separate from account-bound history.
    pub device_last_played: Vec<DeviceLastPlayed>,
    /// Verified read-only storage entries for installed tools/runtimes from
    /// the same strict manifest scan, kept outside `games`/`installations`.
    pub storage_runtimes: Vec<StorageRuntimeEntry>,
    /// Storage views need all copies. Keep the normal game list keyed by AppId.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub installations: Vec<InstalledGame>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub incomplete_scans: Vec<PathBuf>,
    /// Per-root volume identities captured coherently (before and after scan)
    /// for this exact published `LocalState` batch.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub scanned_volumes: Vec<(PathBuf, std::result::Result<odin_storage::LibraryId, odin_storage::StorageError>)>,
    /// Monotonic scan generation paired with `scanned_volumes`.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub scanned_volume_gen: u64,
    pub accounts: Vec<LocalAccount>,
    /// Per-app `LaunchOptions` read from Steam's `localconfig.vdf` (trimmed, non-empty).
    pub steam_launch_options: HashMap<AppId, String>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LocalState {
    /// Exact volume proof for `root` paired with THIS published inventory and
    /// cross-checked against the latest discovery volume cache.
    pub fn scanned_library(
        &self,
        root: &Path,
    ) -> std::result::Result<odin_storage::LibraryId, odin_storage::StorageError> {
        let paired = self
            .scanned_volumes
            .iter()
            .find(|(path, _)| path == root)
            .map(|(_, id)| odin_storage::validate_scanned_entry(root, id.clone()))
            .unwrap_or(Err(odin_storage::StorageError::IdentityUnknown));
        let (live, published_gen) = odin_storage::scanned_library_with_generation(root);
        reconcile_published_volume_with_generation(
            paired,
            self.scanned_volume_gen,
            live,
            published_gen,
            odin_storage::StorageError::LibraryChanged,
            odin_storage::StorageError::IdentityUnknown,
        )
    }
}

/// Find the Steam install folder for this machine.
pub fn find_steam_root() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("STEAM_ROOT") {
        return Some(PathBuf::from(p));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        if let Some(p) = windows_registry_path() {
            candidates.push(p);
        }
        candidates.push(r"C:\Program Files (x86)\Steam".into());
        candidates.push(r"C:\Program Files\Steam".into());
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".local/share/Steam"));
        candidates.push(home.join(".steam/steam"));
        candidates.push(home.join("Library/Application Support/Steam"));
        candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
    }

    candidates
        .into_iter()
        .find(|p| p.join("steamapps").is_dir())
}

#[cfg(windows)]
fn windows_registry_path() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("SteamPath"))?;
    let value = line.split("REG_SZ").nth(1)?.trim();
    Some(PathBuf::from(value.replace('/', "\\")))
}

fn read_vdf(path: &Path) -> Result<vdf::Obj> {
    let bytes = fs::read(path).map_err(|e| Error::Io(path.into(), e))?;
    let text = steam_settings::decode_vdf_lossy(&bytes)
        .ok_or_else(|| Error::Parse(path.into(), vdf::Error::Eof))?;
    vdf::parse(&text).map_err(|e| Error::Parse(path.into(), e))
}

fn has_complete_installation(game: &InstalledGame) -> bool {
    game.state == InstallState::Installed
        && fs::symlink_metadata(&game.install_dir)
            .is_ok_and(|meta| meta.is_dir() && !is_symlink_or_reparse(&meta))
}

/// Split the sorted rows into the primary per-AppId list and all copies.
/// Within duplicate AppIDs, prefer a fully installed row with a real content
/// directory. Equal candidates keep their original sort order.
fn merge_installations(mut rows: Vec<InstalledGame>) -> (Vec<InstalledGame>, Vec<InstalledGame>) {
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.library.cmp(&b.library))
            .then_with(|| a.install_dir.cmp(&b.install_dir))
    });

    // Delay metadata lookups until an AppID actually has duplicate rows.
    let mut preferred = HashMap::<AppId, (usize, Option<bool>)>::new();
    for (index, row) in rows.iter().enumerate() {
        let (winner, complete) = preferred.entry(row.app_id).or_insert((index, None));
        if *winner == index {
            continue;
        }
        let complete = complete.get_or_insert_with(|| has_complete_installation(&rows[*winner]));
        if !*complete && has_complete_installation(row) {
            *winner = index;
            *complete = true;
        }
    }

    let primary = rows
        .iter()
        .enumerate()
        .filter(|(index, row)| preferred[&row.app_id].0 == *index)
        .map(|(_, row)| row.clone())
        .collect();
    (primary, rows)
}

/// The same selection for the scan and for account-bound consumers. Never
/// use a multiply-marked or multiply-listed owner as personal evidence.
pub fn selected_local_history_owner(accounts: &[LocalAccount]) -> Option<model::SteamId> {
    let mut marked = accounts.iter().filter(|a| a.most_recent);
    let selected = marked.next().or(accounts.first())?;
    (selected.steam_id != 0 && marked.next().is_none()
        && accounts.iter().filter(|a| a.steam_id == selected.steam_id).count() == 1)
        .then_some(selected.steam_id)
}

/// A wall-clock claim is only a date when the time source is known and the
/// timestamp is positive and not in the future. No installed/mtime fallback.
pub fn valid_personal_last_played(value: Option<u64>, now: Option<u64>) -> Option<u64> {
    value.filter(|&date| date > 0 && now.is_some_and(|now| date <= now))
}

fn project_personal_history(games: &mut [InstalledGame], usage: Option<&HashMap<AppId, Usage>>,
    now: Option<u64>) -> Vec<DeviceLastPlayed> {
    let mut device = Vec::new();
    for game in games {
        if let Some(unix_seconds) = game.last_played {
            device.push(DeviceLastPlayed { app_id: game.app_id, library: game.library.clone(),
                install_dir: game.install_dir.clone(), unix_seconds });
        }
        let personal = usage.and_then(|usage| usage.get(&game.app_id));
        // Even an absent or malformed localconfig entry must clear the shared
        // manifest date. Both the primary and all-copy UI rows use this projection.
        game.playtime_minutes = personal.and_then(|u| u.playtime_minutes);
        game.last_played = valid_personal_last_played(personal.and_then(|u| u.last_played), now);
    }
    device
}

/// Load the full local state. Missing optional files are skipped, not errors.
pub fn load(steam_root: Option<PathBuf>) -> Result<LocalState> {
    // No Steam installed: games go to a Steam-shaped folder of our own.
    let root = match steam_root.filter(|p| !p.as_os_str().is_empty()).or_else(find_steam_root) {
        Some(r) => r,
        None => own_root().ok_or(Error::NotFound)?,
    };
    let mut libraries = library_folders(&root)?;
    for lib in extra_libraries() {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !lib.join("steamapps").is_dir() { continue; }
        if !libraries.iter().any(|l| same_path(l, &lib)) {
            libraries.push(lib);
        }
    }
    let accounts = accounts(&root).unwrap_or_else(|e| {
        tracing::warn!("could not read accounts: {e}");
        Vec::new()
    });

    // Retain the existing launch-options selection and single read. A valid
    // full SteamID and unique selected account are additionally required for
    // personal history: low 32-bit folder IDs are not themselves owner proof.
    let usage_account = accounts.iter().find(|a| a.most_recent).or(accounts.first());
    let usage = usage_account.map(|a| playtime(&root, model::account_id(a.steam_id)))
        .unwrap_or_default();
    let personal_usage = selected_local_history_owner(&accounts).and_then(|owner| {
        let account = model::account_id(owner);
        (account != 0 && model::account_to_steam_id(account) == owner
            && usage_account.is_some_and(|a| a.steam_id == owner)).then_some(&usage)
    });

    // Probe volume identities BEFORE scanning manifests, then re-probe AFTER
    // scanning and publish monotonically only once the batch is coherent so
    // an in-flight scan never overwrites global identities ahead of its rows.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scanned_volume_gen = odin_storage::begin_scan_generation();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scanned_before = odin_storage::probe_libraries(&libraries);

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (configured, config_ok) = checked_locations(&root, None);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut incomplete_scans: Vec<_> = configured.into_iter()
        .filter(|path| !libraries.contains(path) || (!config_ok && path == &root))
        .collect();
    let mut storage_runtimes: Vec<StorageRuntimeEntry> = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut games: Vec<InstalledGame> = libraries.iter().flat_map(|lib| {
        let (rows, runtimes, complete) = scan_rows_with_runtimes(lib, false);
        if !complete {
            if !incomplete_scans.contains(lib) {
                incomplete_scans.push(lib.clone());
            }
        } else {
            storage_runtimes.extend(runtimes);
        }
        rows
    }).collect();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let mut games: Vec<InstalledGame> = libraries
        .iter()
        .flat_map(|lib| {
            let (rows, runtimes, complete) = scan_rows_with_runtimes(lib, false);
            if complete {
                storage_runtimes.extend(runtimes);
            }
            rows
        })
        .collect();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scanned_volumes = {
        let scanned_after = odin_storage::probe_libraries(&libraries);
        let mut coherent = Vec::with_capacity(scanned_before.len());
        for ((lib, before), (_, after)) in scanned_before.into_iter().zip(scanned_after) {
            let result = match (before, after) {
                (Ok(a), Ok(b)) if a == b => Ok(a),
                (Ok(_), Ok(_)) => Err(odin_storage::StorageError::LibraryChanged),
                (Err(err), _) | (Ok(_), Err(err)) => Err(err),
            };
            if result.is_err() {
                if !incomplete_scans.contains(&lib) {
                    incomplete_scans.push(lib.clone());
                }
                storage_runtimes.retain(|rt| rt.library != lib);
            }
            coherent.push((lib, result));
        }
        let _ = odin_storage::publish_libraries_for_generation(scanned_volume_gen, &coherent);
        coherent
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().map(|time| time.as_secs());
    let device_last_played = project_personal_history(&mut games, personal_usage, now);
    let steam_launch_options: HashMap<AppId, String> = usage
        .iter()
        .filter_map(|(&id, u)| Some((id, u.launch_options.clone()?)))
        .collect();
    let (games, all_installations) = merge_installations(games);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installations = all_installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = all_installations;

    Ok(LocalState {
        steam_root: root, libraries, games, device_last_played, storage_runtimes, accounts, steam_launch_options,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        installations,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        incomplete_scans,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        scanned_volumes,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        scanned_volume_gen,
    })
}

fn dirs() -> Option<directories::ProjectDirs> {
    // The names the app's other settings folders use.
    directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
}

/// Where games and Steam's caches go when no Steam is installed (a folder
/// shaped like a Steam install), created on first use.
pub fn own_root() -> Option<PathBuf> {
    let root = dirs()?.data_local_dir().join("Steam");
    fs::create_dir_all(root.join("steamapps")).ok()?;
    Some(root)
}

fn libraries_file() -> Option<PathBuf> {
    Some(dirs()?.config_dir().join("libraries.txt"))
}

/// Existing configuration for the install picker, including offline drives.
/// Never use these unfiltered paths for scanning, automatic selection or writes.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn install_locations(root: &Path, selected: Option<&Path>) -> Vec<PathBuf> {
    checked_locations(root, selected).0
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn checked_locations(root: &Path, selected: Option<&Path>) -> (Vec<PathBuf>, bool) {
    let mut complete = true;
    let doc = if root.is_absolute() {
        match read_vdf(&root.join("steamapps/libraryfolders.vdf")) {
            Ok(value) => Some(value),
            Err(Error::Io(_, e)) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => { complete = false; None }
        }
    } else { None };
    let extras = match libraries_file().map(fs::read_to_string) {
        Some(Ok(text)) => text,
        Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        _ => { complete = false; String::new() }
    };
    (odin_storage::configured_roots(root, doc.as_ref(), &extras, selected), complete)
}

/// Remember an explicitly confirmed, already existing extra library. Do not
/// create a missing mount point or rewrite Steam's libraryfolders.vdf.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn remember_install_location(id: &odin_storage::LibraryId) -> std::result::Result<(), odin_storage::StorageError> {
    use odin_storage::StorageError;
    let root = id.root();
    let _guard = odin_storage::recheck(root, Some(id))?;
    let value = root.to_str().filter(|s| !s.contains(['\n', '\r']) && s.trim() == *s).ok_or(StorageError::UnsafeDirectory)?;
    let path = libraries_file().ok_or(StorageError::Unavailable)?;
    let mut text = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(StorageError::PermissionDenied),
    };
    if text.lines().any(|s| Path::new(s.trim()) == root) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(value);
    text.push('\n');
    steam_settings::write_vdf_atomic(&path, text.as_bytes()).map_err(|_| StorageError::PermissionDenied)
}

/// Library folders added in Aurora (one per line), on top of the ones
/// Steam lists. They work with or without a Steam install.
pub fn extra_libraries() -> Vec<PathBuf> {
    let Some(text) = libraries_file().and_then(|f| fs::read_to_string(f).ok()) else { return Vec::new() };
    text.lines().map(str::trim).filter(|l| !l.is_empty() && *l != isolated_library::PRIVATE_MARKER)
        .map(PathBuf::from).filter(|p| p.is_dir()).collect()
}

/// Aurora-only registration. The legacy desktop API below also syncs Steam;
/// the game-mode flow must never delegate to it.
pub use isolated_library::{add_aurora_library_isolated, discover_writable_library_candidates, LibraryCandidate};

mod isolated_library {
    use super::{libraries_file, same_library_path};
    use std::{fs, io, path::{Component, Path, PathBuf}};
    use std::io::{Read, Write};

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, message)
    }

    fn check_path(path: &Path) -> io::Result<&str> {
        path.to_str().filter(|s| path.is_absolute() && s.trim() == *s
            && !s.chars().any(char::is_control)
            && !path.components().any(|c| matches!(c, Component::ParentDir)))
            .ok_or_else(|| invalid("expected an absolute path without traversal or control characters"))
    }

    fn redirected(m: &fs::Metadata) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT, including junctions
        }
        #[cfg(not(windows))]
        { m.file_type().is_symlink() }
    }

    /// Keep the destination directory stable across validation and creation.
    struct Directory {
        anchor: PathBuf,
        #[cfg(target_os = "linux")]
        fd: fs::File,
        #[cfg(windows)]
        _held: Vec<fs::File>,
    }

    impl Directory {
        fn open(path: &Path, create: bool) -> io::Result<Self> {
            check_path(path)?;
            let mut anchor = PathBuf::new();
            #[cfg(target_os = "linux")]
            let mut last = None;
            #[cfg(windows)]
            let mut held = Vec::new();
            for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
                let next = ancestor.file_name().map_or_else(|| ancestor.to_owned(), |n| anchor.join(n));
                let entry = match fs::symlink_metadata(&next) {
                    Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                        match fs::create_dir(&next) {
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                            other => other?,
                        }
                        fs::symlink_metadata(&next)?
                    }
                    other => other?,
                };
                if redirected(&entry) || !entry.is_dir() {
                    return Err(invalid("expected a real directory, not a link or reparse point"));
                }
                #[cfg(target_os = "linux")]
                {
                    use std::os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}};
                    // O_PATH pins directories without opening a raced FIFO/device for I/O.
                    let file = fs::File::options().read(true).custom_flags(0o10000000).open(&next)?;
                    let m = file.metadata()?;
                    if !m.is_dir() || (m.dev(), m.ino()) != (entry.dev(), entry.ino()) {
                        return Err(invalid("directory changed during validation"));
                    }
                    anchor = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
                    last = Some(file);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    // Open the reparse point itself; no delete sharing while this guard lives.
                    let f = fs::OpenOptions::new().access_mode(0x80).share_mode(3)
                        .custom_flags(0x0200_0000 | 0x0020_0000).open(&next)?;
                    let m = f.metadata()?;
                    if !m.is_dir() || redirected(&m) { return Err(invalid("redirected directory")); }
                    held.push(f);
                }
                #[cfg(not(target_os = "linux"))]
                { anchor = next; }
            }
            Ok(Self {
                anchor,
                #[cfg(target_os = "linux")]
                fd: last.ok_or_else(|| invalid("no directory"))?,
                #[cfg(windows)]
                _held: held,
            })
        }

        #[cfg(target_os = "linux")]
        fn identity(&self) -> io::Result<(u64, u64, u64)> {
            use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
            let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", self.fd.as_raw_fd()))?;
            let mount = info.lines().find_map(|s| s.strip_prefix("mnt_id:")?.trim().parse().ok())
                .ok_or_else(|| invalid("cannot identify mounted volume"))?;
            let m = self.fd.metadata()?;
            Ok((mount, m.dev(), m.ino()))
        }
    }

    fn writable(path: &Path) -> io::Result<()> {
        if fs::metadata(path)?.permissions().readonly() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only directory"));
        }
        #[cfg(target_os = "linux")]
        {
            use std::{ffi::{c_char, c_int, CString}, os::unix::ffi::OsStrExt};
            unsafe extern "C" {
                fn faccessat(dirfd: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int;
            }
            let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid("invalid path"))?;
            // AT_FDCWD, W_OK|X_OK, AT_EACCESS: account for ACLs and read-only mounts without a write probe.
            if unsafe { faccessat(-100, name.as_ptr(), 3, 0x200) } != 0 { return Err(io::Error::last_os_error()); }
        }
        Ok(())
    }

    fn check_apps(root: &Directory, create: bool) -> io::Result<()> {
        writable(&root.anchor)?;
        let path = root.anchor.join("steamapps");
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create { return Ok(()); }
                match fs::create_dir(&path) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    other => other?,
                }
                fs::symlink_metadata(&path)?
            }
            other => other?,
        };
        if redirected(&meta) || !meta.is_dir() { return Err(invalid("steamapps is not a real directory")); }
        writable(&path)
    }

    #[derive(Debug, Clone)]
    pub struct LibraryCandidate {
        pub path: PathBuf,
        pub available_bytes: u64,
        #[cfg(target_os = "linux")]
        identity: (u64, u64, u64),
    }

    #[cfg(target_os = "linux")]
    fn media_mounts() -> io::Result<Vec<(u64, PathBuf)>> {
        // mountinfo is per-process. Use only exact, read-write /run/media/<user>/<volume> mounts.
        let table = fs::read_to_string("/proc/self/mountinfo")?;
        Ok(table.lines().filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let mut cols = left.split_ascii_whitespace();
            let id = cols.next()?.parse().ok()?;
            let point = cols.nth(3)?;
            if !cols.next()?.split(',').any(|v| v == "rw")
                || !right.split_ascii_whitespace().nth(2)?.split(',').any(|v| v == "rw") { return None; }
            let path = PathBuf::from(point.replace("\\040", " ").replace("\\011", "\t")
                .replace("\\012", "\n").replace("\\134", "\\"));
            let relative = path.strip_prefix("/run/media").ok()?;
            (relative.components().count() == 2).then_some((id, path))
        }).collect())
    }

    /// Read-only discovery; Windows deliberately defers folder selection to the desktop entry.
    pub fn discover_writable_library_candidates(existing: &[PathBuf]) -> Vec<LibraryCandidate> {
        #[cfg(target_os = "linux")]
        {
            let mut roots: Vec<_> = media_mounts().unwrap_or_default().into_iter()
                .map(|(id, p)| (Some(id), p)).collect();
            if let Some(home) = directories::BaseDirs::new() {
                roots.push((None, home.home_dir().to_owned()));
            }
            let mut out = Vec::new();
            for (expected_mount, path) in roots {
                if check_path(&path).is_err() || path.parent().is_none()
                    || existing.iter().any(|p| same_library_path(p, &path) || (expected_mount.is_some() && p.starts_with(&path)))
                    || out.iter().any(|c: &LibraryCandidate| c.path == path) { continue; }
                let Ok(dir) = Directory::open(&path, false) else { continue };
                let Ok(identity) = dir.identity() else { continue };
                if expected_mount.is_some_and(|m| m != identity.0) || check_apps(&dir, false).is_err() { continue; }
                let Ok(available_bytes) = fs4::available_space(&dir.anchor) else { continue };
                if available_bytes > 0 { out.push(LibraryCandidate { path, available_bytes, identity }); }
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            out
        }
        #[cfg(not(target_os = "linux"))]
        { let _ = existing; Vec::new() }
    }

    fn private_file() -> io::Result<PathBuf> {
        libraries_file().ok_or_else(|| io::Error::other("no Aurora settings folder"))
    }

    /// Register an explicitly chosen, existing folder, never the legacy Steam synchronizer.
    pub fn add_aurora_library_isolated(path: &Path) -> io::Result<()> {
        register(path, &private_file()?, None)
    }

    impl LibraryCandidate {
        /// UI confirmation checks the identity the picker actually displayed; never adopt a replacement SD.
        pub fn add_aurora_library_isolated(&self) -> io::Result<()> {
            register(&self.path, &private_file()?, Some(self))
        }
    }

    // Existing parsers consume absolute paths one per line. This comment preserves that
    // format while preventing later desktop/steamhost sync from exporting private roots.
    pub(super) const PRIVATE_MARKER: &str = "# aurora-library: local-only";
    const CONFIG_LIMIT: u64 = 1024 * 1024;

    pub(super) fn private_roots(text: &str) -> Vec<PathBuf> {
        text.lines().zip(text.lines().skip(1)).filter_map(|(mark, raw)| {
            let path = Path::new(raw.trim());
            (mark == PRIVATE_MARKER && check_path(path).is_ok()).then(|| path.to_owned())
        }).collect()
    }

    pub(super) fn sync_exclusions() -> io::Result<Vec<PathBuf>> {
        let Some(file) = libraries_file() else { return Ok(Vec::new()); };
        Ok(private_roots(&read_config(&file, false)?))
    }

    fn read_config(file: &Path, for_update: bool) -> io::Result<String> {
        let entry = match fs::symlink_metadata(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
            other => other?,
        };
        if redirected(&entry) || !entry.is_file() { return Err(invalid("libraries.txt is not a regular file")); }
        if for_update && entry.permissions().readonly() { return Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only libraries.txt")); }
        let mut opts = fs::File::options();
        opts.read(true);
        #[cfg(target_os = "linux")]
        { use std::os::unix::fs::OpenOptionsExt; opts.custom_flags(0o4000); } // O_NONBLOCK
        #[cfg(windows)]
        { use std::os::windows::fs::OpenOptionsExt; opts.custom_flags(0x0020_0000); }
        let f = opts.open(file)?;
        let m = f.metadata()?;
        if !m.is_file() || redirected(&m) { return Err(invalid("libraries.txt changed during validation")); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (m.dev(), m.ino()) != (entry.dev(), entry.ino()) { return Err(invalid("libraries.txt changed")); }
        }
        let mut text = String::new();
        f.take(CONFIG_LIMIT + 1).read_to_string(&mut text)?;
        if text.len() as u64 > CONFIG_LIMIT { return Err(invalid("libraries.txt is too large")); }
        Ok(text)
    }

    fn replace_config(dir: &Directory, text: &[u8]) -> io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        if text.is_empty() {
            return Err(invalid("refusing to write empty libraries.txt"));
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
        for _ in 0..32 {
            let tmp = dir.anchor.join(format!(".libraries.{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
            let mut f = match opts.open(&tmp) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                other => other?,
            };
            let result = f.write_all(text)
                .and_then(|()| f.flush())
                .and_then(|()| f.sync_all())
                .and_then(|()| {
                    let len = f.metadata()?.len();
                    if len != text.len() as u64 {
                        Err(io::Error::new(io::ErrorKind::WriteZero, "staged libraries.txt size mismatch"))
                    } else {
                        Ok(())
                    }
                });
            drop(f);
            let result = result.and_then(|()| fs::rename(&tmp, dir.anchor.join("libraries.txt")));
            if result.is_err() {
                let _ = fs::remove_file(tmp);
            } else {
                #[cfg(unix)]
                if let Ok(parent) = fs::File::open(&dir.anchor) {
                    let _ = parent.sync_all();
                }
            }
            return result;
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "cannot reserve temporary libraries.txt"))
    }

    fn register(path: &Path, config: &Path, expected: Option<&LibraryCandidate>) -> io::Result<()> {
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _writer = WRITER.lock().map_err(|_| io::Error::other("library configuration unavailable"))?;
        let name = check_path(path)?;
        if path.parent().is_none() { return Err(invalid("refusing filesystem root")); }
        let root = Directory::open(path, false)?;
        #[cfg(target_os = "linux")]
        {
            let identity = root.identity()?;
            if expected.is_some_and(|c| c.identity != identity) {
                return Err(invalid("selected volume changed; select it again"));
            }
            if path.starts_with("/run/media") && !media_mounts()?.iter().any(|(m, p)| *m == identity.0 && path.starts_with(p)) {
                return Err(invalid("selected volume is no longer mounted read-write"));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = expected;
        check_apps(&root, false)?;
        let dir = Directory::open(config.parent().ok_or_else(|| invalid("no settings folder"))?, true)?;
        writable(&dir.anchor)?;
        let mut text = read_config(&dir.anchor.join("libraries.txt"), true)?;
        if text.lines().any(|line| same_library_path(Path::new(line.trim()), path)) { return check_apps(&root, true); }
        if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
        text.push_str(PRIVATE_MARKER);
        text.push('\n');
        text.push_str(name);
        text.push('\n');
        if text.len() as u64 > CONFIG_LIMIT { return Err(invalid("libraries.txt would exceed its size limit")); }
        check_apps(&root, true)?;
        replace_config(&dir, text.as_bytes())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct Fixture(PathBuf);
        impl Fixture {
            fn new() -> Self {
                static SEQ: AtomicU64 = AtomicU64::new(0);
                loop {
                    let path = std::env::temp_dir().join(format!("aurora-isolated-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
                    match fs::create_dir(&path) {
                        Ok(()) => return Self(path),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => panic!("create fixture: {e}"),
                    }
                }
            }
        }
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
        }

        #[test]
        fn private_registration_is_idempotent_and_never_touches_steam_vdf() {
            let fixture = Fixture::new();
            let root = fixture.0.join("target");
            let cfg = fixture.0.join("Aurora").join("libraries.txt");
            fs::create_dir(&root).unwrap();
            fs::create_dir(cfg.parent().unwrap()).unwrap();
            fs::write(&cfg, b"offline-drive").unwrap();
            register(&root, &cfg, None).unwrap();
            let apps = root.join("steamapps");
            assert!(apps.is_dir());
            assert!(!apps.join("libraryfolders.vdf").exists());
            assert!(!root.join("config/libraryfolders.vdf").exists());
            let expected = format!("offline-drive\n{PRIVATE_MARKER}\n{}\n", root.display());
            let excluded = private_roots(&expected);
            assert_eq!(excluded, [root.clone()]);
            assert!(!crate::sync_nonprivate_steam_libraries(&root, std::slice::from_ref(&root), &excluded).unwrap());
            assert!(!apps.join("libraryfolders.vdf").exists());
            assert_eq!(fs::read_to_string(&cfg).unwrap(), expected);
            fs::write(apps.join("libraryfolders.vdf"), b"untouched: steamapps").unwrap();
            fs::create_dir(root.join("config")).unwrap();
            fs::write(root.join("config/libraryfolders.vdf"), b"untouched: config").unwrap();
            register(&root, &cfg, None).unwrap();
            assert!(!crate::sync_nonprivate_steam_libraries(&root, std::slice::from_ref(&root), &excluded).unwrap());
            assert_eq!(fs::read_to_string(&cfg).unwrap(), expected);
            assert_eq!(fs::read(apps.join("libraryfolders.vdf")).unwrap(), b"untouched: steamapps");
            assert_eq!(fs::read(root.join("config/libraryfolders.vdf")).unwrap(), b"untouched: config");
            assert_eq!(fs::read_dir(cfg.parent().unwrap()).unwrap().count(), 1);
        }

        #[test]
        fn refuses_missing_relative_traversal_and_readonly_without_registering() {
            let fixture = Fixture::new();
            let root = fixture.0.join("target");
            let cfg = fixture.0.join("Aurora").join("libraries.txt");
            for path in [root.clone(), PathBuf::from("relative"), fixture.0.join("other/../target")] {
                assert!(register(&path, &cfg, None).is_err(), "{path:?}");
            }
            assert!(!root.exists());
            fs::create_dir(&root).unwrap();
            let original = fs::metadata(&root).unwrap().permissions();
            let mut blocked = original.clone();
            blocked.set_readonly(true);
            fs::set_permissions(&root, blocked).unwrap();
            let result = register(&root, &cfg, None);
            fs::set_permissions(&root, original).unwrap();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert!(!cfg.exists());
            assert!(!root.join("steamapps").exists());
        }

        #[cfg(unix)]
        #[test]
        fn refuses_ancestor_steamapps_and_config_symlinks() {
            use std::os::unix::fs::symlink;
            let fixture = Fixture::new();
            let target = fixture.0.join("real");
            let alias = fixture.0.join("alias");
            let cfg = fixture.0.join("config/libraries.txt");
            fs::create_dir_all(target.join("volume")).unwrap();
            symlink(&target, &alias).unwrap();
            assert!(register(&alias.join("volume"), &cfg, None).is_err());
            assert!(!target.join("volume/steamapps").exists());
            symlink(&alias, target.join("volume/steamapps")).unwrap();
            assert!(register(&target.join("volume"), &cfg, None).is_err());
            fs::remove_file(target.join("volume/steamapps")).unwrap();
            fs::create_dir(cfg.parent().unwrap()).unwrap();
            let guard = fixture.0.join("guard");
            fs::write(&guard, "preserve").unwrap();
            symlink(&guard, &cfg).unwrap();
            assert!(register(&target.join("volume"), &cfg, None).is_err());
            assert_eq!(fs::read_to_string(&guard).unwrap(), "preserve");
            assert!(!target.join("volume/steamapps").exists());
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn changed_candidate_identity_never_registers_a_replacement() {
            let fixture = Fixture::new();
            let path = fixture.0.join("target");
            let cfg = fixture.0.join("config/libraries.txt");
            fs::create_dir(&path).unwrap();
            let shown = LibraryCandidate { identity: Directory::open(&path, false).unwrap().identity().unwrap(),
                available_bytes: 1, path: path.clone() };
            fs::rename(&path, fixture.0.join("old")).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(register(&path, &cfg, Some(&shown)).is_err());
            assert!(!path.join("steamapps").exists());
            assert!(!cfg.exists());
        }
    }
}

/// Remember a library folder (and give it a `steamapps` folder).
pub fn add_library(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path.join("steamapps"))?;
    let file = libraries_file().ok_or_else(|| std::io::Error::other("no settings folder"))?;
    let existing = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut list: Vec<PathBuf> = existing.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect();
    if !list.iter().any(|l| same_path(l, path)) {
        list.push(path.to_path_buf());
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let text: String = list.iter().map(|p| format!("{}\n", p.display())).collect();
        steam_settings::write_vdf_atomic(&file, text.as_bytes())?;
    }
    if let Some(root) = find_steam_root() {
        if let Err(e) = sync_steam_library_folders(&root, std::slice::from_ref(&path.to_path_buf())) {
            tracing::warn!("couldn't sync {} into Steam's libraryfolders.vdf: {e}", path.display());
        }
    }
    Ok(())
}

/// Derive the Steam library root (`<lib>`) from a game or soundtrack install
/// directory (`<lib>/steamapps/common/<game>` or `<lib>/steamapps/music/<ost>`).
pub fn library_of_install_dir(install_dir: &Path) -> Option<PathBuf> {
    let bucket = install_dir.parent()?;
    let bucket_name = bucket.file_name()?.to_string_lossy();
    if !bucket_name.eq_ignore_ascii_case("common") && !bucket_name.eq_ignore_ascii_case(MUSIC_KIND) {
        return None;
    }
    let steamapps = bucket.parent()?;
    if !steamapps.file_name()?.to_string_lossy().eq_ignore_ascii_case("steamapps") {
        return None;
    }
    let lib = steamapps.parent()?;
    if lib.as_os_str().is_empty() {
        return None;
    }
    Some(lib.to_path_buf())
}

fn read_library_folder_meta(lib: &Path) -> (Option<String>, Option<String>) {
    let Ok(doc) = read_vdf(&lib.join("libraryfolder.vdf")) else {
        return (None, None);
    };
    let Some(lf) = doc.obj("libraryfolder") else {
        return (None, None);
    };
    let contentid = lf.str("contentid").map(str::trim).filter(|s| !s.is_empty() && *s != "0").map(String::from);
    let label = lf.str("label").map(String::from);
    (contentid, label)
}

fn same_library_path(a: &Path, b: &Path) -> bool {
    if same_path(a, b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => same_path(&ca, &cb),
        _ => false,
    }
}

/// Ensure `libraries` are registered in Steam's `libraryfolders.vdf`
/// (`steamapps/libraryfolders.vdf` and `config/libraryfolders.vdf`) so
/// Valve's engine (`steamhost` / `steamclient`) finds installed games and
/// their Workshop content (`steamapps/workshop/appworkshop_<appid>.acf`).
///
/// For each valid library (one with an existing `steamapps/` directory):
/// - If an entry already points to that path, it is left unchanged.
/// - Otherwise, if `<lib>/libraryfolder.vdf` has a non-zero `contentid`
///   matching an existing entry whose recorded path is no longer mounted
///   (no `steamapps/` directory), that entry's `"path"` is updated in place
///   so Steam keeps its metadata and avoids duplicate `contentid`s.
/// - Otherwise, a new numbered entry is appended.
///
/// Returns `Ok(true)` if any `libraryfolders.vdf` file was updated.
pub fn sync_steam_library_folders(steam_root: &Path, libraries: &[PathBuf]) -> std::io::Result<bool> {
    let excluded = isolated_library::sync_exclusions()?;
    sync_nonprivate_steam_libraries(steam_root, libraries, &excluded)
}

fn read_existing_libraryfolders_vdf(path: &Path) -> std::io::Result<Option<(bool, vdf::Obj)>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if is_symlink_or_reparse(&meta) {
        return Ok(None);
    }
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing non-regular libraryfolders.vdf at {}", path.display()),
        ));
    }
    let text = fs::read_to_string(path).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to overwrite unreadable {}: {e}", path.display()),
        )
    })?;
    let (has_bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    if body.trim().is_empty() || body.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to overwrite empty or NUL-corrupted {}", path.display()),
        ));
    }
    let doc = vdf::parse(body).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to overwrite malformed {}: {e}", path.display()),
        )
    })?;
    if doc.obj("libraryfolders").is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to overwrite {} without libraryfolders object", path.display()),
        ));
    }
    Ok(Some((has_bom, doc)))
}

fn verify_libraryfolders_preserved(before: &vdf::Obj, after: &vdf::Obj) -> std::io::Result<()> {
    let before_siblings: Vec<_> = before
        .0
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("libraryfolders"))
        .collect();
    let after_siblings: Vec<_> = after
        .0
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("libraryfolders"))
        .collect();
    if before_siblings != after_siblings {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "libraryfolders.vdf update would alter unrelated top-level sections",
        ));
    }
    let (Some(before_lf), Some(after_lf)) = (before.obj("libraryfolders"), after.obj("libraryfolders")) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "generated libraryfolders.vdf missing libraryfolders object",
        ));
    };
    for (key, before_val) in &before_lf.0 {
        let Some(after_val) = after_lf.get(key) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("libraryfolders.vdf update would drop existing key {key:?}"),
            ));
        };
        if let Some(before_entry) = before_val.as_obj() {
            let Some(after_entry) = after_val.as_obj() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("libraryfolders.vdf update would corrupt object entry {key:?}"),
                ));
            };
            for (field_k, field_v) in &before_entry.0 {
                if field_k.eq_ignore_ascii_case("path") {
                    continue;
                }
                if after_entry.get(field_k) != Some(field_v) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("libraryfolders.vdf update would alter {key}/{field_k}"),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn sync_nonprivate_steam_libraries(steam_root: &Path, libraries: &[PathBuf], excluded: &[PathBuf]) -> std::io::Result<bool> {
    let valid_libs: Vec<&Path> = libraries
        .iter()
        .map(PathBuf::as_path)
        .filter(|lib| !excluded.iter().any(|p| same_library_path(p, lib)))
        .filter(|lib| lib.join("steamapps").is_dir())
        .collect();
    if valid_libs.is_empty() {
        return Ok(false);
    }

    let steamapps_vdf = steam_root.join("steamapps").join("libraryfolders.vdf");
    let config_vdf = steam_root.join("config").join("libraryfolders.vdf");

    // Never overwrite a damaged/malformed existing libraryfolders.vdf with a fresh stub.
    let steamapps_existing = read_existing_libraryfolders_vdf(&steamapps_vdf)?;
    let config_existing = read_existing_libraryfolders_vdf(&config_vdf)?;

    let (has_bom, mut doc) = match (steamapps_existing, config_existing) {
        (Some(existing), _) | (None, Some(existing)) => existing,
        (None, None) => {
            let root_entry = vdf::Obj::default()
                .with("path", steam_root.to_string_lossy().into_owned())
                .with("label", "")
                .with("contentid", "0")
                .with("totalsize", "0")
                .with_obj("apps", vdf::Obj::default());
            let lf = vdf::Obj::default().with_obj("0", root_entry);
            (false, vdf::Obj::default().with_obj("libraryfolders", lf))
        }
    };
    let before_doc = doc.clone();

    let lf_idx = doc
        .0
        .iter()
        .position(|(k, _)| k.eq_ignore_ascii_case("libraryfolders"))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "libraryfolders section missing"))?;
    let vdf::Value::Obj(ref mut lf) = doc.0[lf_idx].1 else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "libraryfolders is not a VDF object"));
    };

    let mut changed = false;

    for lib in valid_libs {
        let already_present = lf.0.iter().any(|(_, v)| {
            let existing = v.as_str().or_else(|| v.get("path").and_then(|p| p.as_str()));
            existing.is_some_and(|p| same_library_path(Path::new(p), lib))
        });
        if already_present {
            continue;
        }

        let (contentid, label) = read_library_folder_meta(lib);
        let lib_str = lib.to_string_lossy().into_owned();

        // If the same library (by contentid) is recorded under an unmounted/stale path,
        // update its "path" in place instead of creating a duplicate contentid entry.
        let mut updated_in_place = false;
        if let Some(ref cid) = contentid {
            for (_, v) in &mut lf.0 {
                let vdf::Value::Obj(entry) = v else { continue };
                let entry_cid = entry.str("contentid").map(str::trim);
                if entry_cid != Some(cid.as_str()) {
                    continue;
                }
                let old_mounted = entry
                    .str("path")
                    .is_some_and(|p| Path::new(p).join("steamapps").is_dir());
                if old_mounted {
                    continue;
                }
                if let Some((_, val)) = entry.0.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("path")) {
                    *val = vdf::Value::Str(lib_str.clone());
                } else {
                    entry.0.insert(0, ("path".into(), vdf::Value::Str(lib_str.clone())));
                }
                updated_in_place = true;
                changed = true;
                break;
            }
        }
        if updated_in_place {
            continue;
        }

        let next_key = lf
            .0
            .iter()
            .filter_map(|(k, _)| k.parse::<usize>().ok())
            .max()
            .map_or(0, |m| m + 1)
            .to_string();

        let entry = vdf::Obj::default()
            .with("path", lib_str)
            .with("label", label.unwrap_or_default())
            .with("contentid", contentid.unwrap_or_else(|| "0".into()))
            .with("totalsize", "0")
            .with_obj("apps", vdf::Obj::default());
        lf.0.push((next_key, vdf::Value::Obj(entry)));
        changed = true;
    }

    if !changed {
        return Ok(false);
    }

    let body = vdf::write(&doc);
    let reparsed = vdf::parse(&body).map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("generated invalid libraryfolders.vdf: {e}"))
    })?;
    verify_libraryfolders_preserved(&before_doc, &reparsed)?;
    let serialized = if has_bom {
        format!("\u{feff}{body}")
    } else {
        body
    };

    let mut targets = Vec::with_capacity(2);
    if steam_root.join("steamapps").is_dir() {
        targets.push(steamapps_vdf);
    }
    if steam_root.join("config").is_dir() {
        targets.push(config_vdf);
    }

    let mut wrote_any = false;
    for target in targets {
        if fs::symlink_metadata(&target).is_ok_and(|m| is_symlink_or_reparse(&m)) {
            continue;
        }
        steam_settings::write_text_vdf_atomic(&target, &serialized)?;
        wrote_any = true;
    }
    Ok(wrote_any)
}

/// All library folders listed in `steamapps/libraryfolders.vdf`.
pub fn library_folders(root: &Path) -> Result<Vec<PathBuf>> {
    let path = root.join("steamapps").join("libraryfolders.vdf");
    let mut libs = vec![root.to_path_buf()];
    if let Ok(doc) = read_vdf(&path) {
        if let Some(lf) = doc.obj("libraryfolders") {
            for (_, v) in lf.iter() {
                // Old format: "1" "D:\\Games". New format: "1" { "path" "..." }
                let p = v.as_str().or_else(|| v.get("path").and_then(|p| p.as_str()));
                if let Some(p) = p {
                    libs.push(PathBuf::from(p));
                }
            }
        }
    }
    libs.sort();
    libs.dedup_by(|a, b| same_path(a, b));
    libs.retain(|p| p.join("steamapps").is_dir());
    Ok(libs)
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) { return a == b; }
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
    norm(a).trim_end_matches('\\') == norm(b).trim_end_matches('\\')
}

/// Read every `appmanifest_*.acf` in one library.
pub fn scan_library(lib: &Path) -> Vec<InstalledGame> {
    scan_rows(lib, false).0
}

/// Read every `appmanifest_*.acf` in one library, returning games and strictly
/// verified read-only storage tool/runtime entries from the same pass. Any
/// malformed or misnamed manifest marks the scan incomplete and clears
/// read-only runtime entries for this root.
pub fn scan_library_with_runtimes(lib: &Path) -> (Vec<InstalledGame>, Vec<StorageRuntimeEntry>, bool) {
    scan_rows_with_runtimes(lib, false)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn move_owners(lib: &Path) -> std::result::Result<Vec<InstalledGame>, String> {
    let (rows, complete) = scan_rows(lib, true);
    if !complete { return Err("Some library files could not be read. Check the drive and rescan.".into()); }
    Ok(rows)
}

fn scan_rows(lib: &Path, ownership: bool) -> (Vec<InstalledGame>, bool) {
    let (games, _, complete) = scan_rows_with_runtimes(lib, ownership);
    (games, complete)
}

fn scan_rows_with_runtimes(
    lib: &Path,
    ownership: bool,
) -> (Vec<InstalledGame>, Vec<StorageRuntimeEntry>, bool) {
    let mut games = Vec::new();
    let mut runtimes = Vec::new();
    let Ok(entries) = fs::read_dir(lib.join("steamapps")) else {
        return (games, runtimes, false);
    };
    let mut complete = true;
    let mut runtimes_complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            runtimes_complete = false;
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
            continue;
        }
        let regular_file = entry.file_type().is_ok_and(|kind| kind.is_file())
            && fs::symlink_metadata(entry.path())
                .is_ok_and(|m| m.is_file() && !is_symlink_or_reparse(&m));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !regular_file {
            complete = false;
            runtimes_complete = false;
            continue;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if !regular_file {
            runtimes_complete = false;
        }
        // Parse tools before filtering so malformed manifests mark incomplete
        // and valid tools project into read-only `StorageRuntimeEntry` rows.
        let strict = ownership || cfg!(all(target_os = "linux", target_arch = "aarch64"));
        match parse_manifest(&entry.path(), lib, true) {
            Ok(Some(g)) => {
                let exact_name = g.app_id != 0 && name == format!("appmanifest_{}.acf", g.app_id);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !exact_name {
                    complete = false;
                    runtimes_complete = false;
                    continue;
                }
                if !ownership && is_tool(g.app_id, &g.name) {
                    if exact_name && regular_file {
                        runtimes.push(StorageRuntimeEntry {
                            app_id: g.app_id,
                            name: g.name,
                            library: g.library,
                            install_dir: g.install_dir,
                            size_on_disk: g.size_on_disk,
                        });
                    } else {
                        runtimes_complete = false;
                    }
                } else {
                    if !exact_name {
                        runtimes_complete = false;
                    }
                    games.push(g);
                }
            }
            Ok(None) => {
                runtimes_complete = false;
                if strict {
                    complete = false;
                }
            }
            Err(err) => {
                complete = false;
                runtimes_complete = false;
                tracing::warn!("{err}");
            }
        }
    }
    if !complete || !runtimes_complete {
        runtimes.clear();
    } else {
        runtimes.sort_by(|a, b| {
            a.library
                .cmp(&b.library)
                .then_with(|| a.app_id.cmp(&b.app_id))
                .then_with(|| a.install_dir.cmp(&b.install_dir))
        });
    }
    (games, runtimes, complete && runtimes_complete)
}

/// Tools and runtimes that show up as "apps" but aren't games.
fn is_tool(app_id: AppId, name: &str) -> bool {
    const TOOLS: &[AppId] = &[228980, 1070560, 1391110, 1628350, 1493710, 1826330, 2180100];
    TOOLS.contains(&app_id)
        || name.starts_with("Proton ")
        || name.starts_with("Steam Linux Runtime")
        || name == "Steamworks Common Redistributables"
}

fn is_windows_reserved(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return true;
    }
    if stem.len() > 3
        && stem.is_char_boundary(3)
        && (stem[..3].eq_ignore_ascii_case("COM") || stem[..3].eq_ignore_ascii_case("LPT"))
        && matches!(&stem[3..], "\u{00b9}" | "\u{00b2}" | "\u{00b3}")
    {
        return true;
    }
    false
}

/// True when `name` is a single safe directory entry name (never empty, `.`,
/// `..`, a path containing `/` or `\`, a drive/ADS `:`, control characters, or
/// a Windows reserved device name).
pub fn is_valid_folder_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name.contains(['/', '\\', ':', '\0']) || name.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    if is_windows_reserved(name) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(s)), None) if !s.is_empty())
}

/// True when `meta` describes a symlink or Windows reparse point / junction.
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Remove only the symlink or NTFS junction at `path` without recursing into
/// its target directory.
pub fn unlink_symlink_or_junction(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return fs::remove_dir(path);
        }
    }
    let _ = meta;
    fs::remove_file(path)
}

pub(crate) fn has_only_normal_components(path: &Path) -> bool {
    let raw = path.as_os_str().to_string_lossy();
    if raw.is_empty() || raw.split(['/', '\\']).any(|seg| seg == "." || seg == "..") {
        return false;
    }
    path.components().all(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::Normal(_)))
}

/// Verify lexically that `dir` is a direct single-folder child of `common`
/// with no `.` / `..` / non-`Normal` path segments.
pub fn validate_common_child(common: &Path, dir: &Path) -> std::result::Result<(), String> {
    if !has_only_normal_components(common) || !has_only_normal_components(dir) {
        return Err(format!("refusing to delete {}: unsafe path components", dir.display()));
    }
    let Some(fname) = dir.file_name().and_then(|n| n.to_str()) else {
        return Err(format!("refusing to delete {}: missing valid folder name", dir.display()));
    };
    if !is_valid_folder_name(fname) {
        return Err(format!("refusing to delete {}: unsafe folder name {fname:?}", dir.display()));
    }
    if dir == common || dir.parent() != Some(common) {
        return Err(format!("refusing to delete {}: not a game folder in {}", dir.display(), common.display()));
    }
    let Ok(rel) = dir.strip_prefix(common) else {
        return Err(format!("refusing to delete {}: not inside {}", dir.display(), common.display()));
    };
    let mut comps = rel.components();
    if !matches!((comps.next(), comps.next()), (Some(Component::Normal(s)), None) if s == fname) {
        return Err(format!("refusing to delete {}: not a direct child of {}", dir.display(), common.display()));
    }
    Ok(())
}

/// True when an `AppState` VDF carries Steam's soundtrack audio-format
/// configuration (`UserConfig` / `MountedConfig` audio format options).
fn manifest_has_music_config(app: &vdf::Obj) -> bool {
    ["UserConfig", "MountedConfig"].into_iter().any(|section| {
        app.obj(section).is_some_and(|cfg| {
            cfg.str("additional_audio_formats").is_some()
                || cfg.str("optional_audio_formats").is_some()
        })
    })
}

fn manifest_unique_value<'a>(obj: &'a vdf::Obj, key: &str) -> Option<Option<&'a vdf::Value>> {
    let mut rows = obj.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key));
    let first = rows.next().map(|(_, v)| v);
    rows.next().is_none().then_some(first)
}

fn manifest_strict_u64(value: &vdf::Value) -> Option<u64> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn manifest_size_on_disk(app: &vdf::Obj) -> u64 {
    match manifest_unique_value(app, "SizeOnDisk") {
        // Duplicate SizeOnDisk keys are ambiguous: return 0 (Unknown).
        None => return 0,
        Some(Some(value)) => match manifest_strict_u64(value) {
            Some(bytes) if bytes > 0 => return bytes,
            Some(0) => {}
            // Present but malformed/negative/non-numeric/overflowing SizeOnDisk
            // is never replaced by a fallback depot sum.
            _ => return 0,
        },
        Some(None) => {}
    }
    let Some(Some(depots_val)) = manifest_unique_value(app, "InstalledDepots") else {
        return 0;
    };
    let Some(depots) = depots_val.as_obj() else {
        return 0;
    };
    if depots.0.is_empty() {
        return 0;
    }
    let mut seen = std::collections::HashSet::with_capacity(depots.0.len());
    let mut total = 0u64;
    for (depot_key, value) in depots.iter() {
        let key = depot_key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
            return 0;
        }
        let Ok(depot_id) = key.parse::<u32>() else {
            return 0;
        };
        if depot_id == 0 || !seen.insert(depot_id) {
            return 0;
        }
        let Some(depot) = value.as_obj() else {
            return 0;
        };
        let Some(Some(size_val)) = manifest_unique_value(depot, "size") else {
            return 0;
        };
        let Some(bytes) = manifest_strict_u64(size_val) else {
            return 0;
        };
        let Some(next) = total.checked_add(bytes) else {
            return 0;
        };
        total = next;
    }
    total
}

fn parse_manifest(path: &Path, lib: &Path, ownership: bool) -> Result<Option<InstalledGame>> {
    let doc = read_vdf(path)?;
    let Some(app) = doc.obj("AppState") else { return Ok(None) };
    let Some(app_id) = app.u64("appid").and_then(|v| AppId::try_from(v).ok()) else { return Ok(None) };
    let name = app.str("name").unwrap_or("Unknown").to_string();
    if !ownership && is_tool(app_id, &name) {
        return Ok(None);
    }
    let Some(raw_install_dir) = app.str("installdir").filter(|s| is_valid_folder_name(s)) else {
        tracing::warn!("ignoring {}: unsafe installdir {:?}", path.display(), app.str("installdir"));
        return Ok(None);
    };
    let steamapps = lib.join("steamapps");
    let common = steamapps.join("common").join(raw_install_dir);
    let music = steamapps.join(MUSIC_KIND).join(raw_install_dir);
    // A soundtrack's content lives under `steamapps/music`. An existing common
    // directory stays authoritative for colliding folder names unless the
    // manifest itself carries Steam's soundtrack audio-format configuration.
    let install_dir = if music.is_dir() && (!common.is_dir() || manifest_has_music_config(app)) {
        music
    } else {
        common
    };
    Ok(Some(InstalledGame {
        app_id,
        name,
        install_dir,
        library: lib.to_path_buf(),
        size_on_disk: manifest_size_on_disk(app),
        last_updated: app.u64("LastUpdated").filter(|&t| t > 0),
        last_update_bytes: app.u64("BytesDownloaded").filter(|&b| b > 0),
        last_played: app.u64("LastPlayed").filter(|&t| t > 0),
        playtime_minutes: None,
        state: InstallState::from_flags(app.u64("StateFlags").unwrap_or(0)),
    }))
}

/// Accounts from `config/loginusers.vdf`, most recent first.
pub fn accounts(root: &Path) -> Result<Vec<LocalAccount>> {
    let doc = read_vdf(&root.join("config").join("loginusers.vdf"))?;
    let mut out: Vec<LocalAccount> = doc
        .obj("users")
        .map(|users| {
            users
                .iter()
                .filter_map(|(id, v)| {
                    let o = v.as_obj()?;
                    Some(LocalAccount {
                        steam_id: id.parse().ok()?,
                        account_name: o.str("AccountName").unwrap_or_default().into(),
                        persona_name: o.str("PersonaName").unwrap_or_default().into(),
                        most_recent: o.str("MostRecent") == Some("1"),
                        last_login: o.u64("Timestamp"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|a| (!a.most_recent, std::cmp::Reverse(a.last_login)));
    Ok(out)
}

#[derive(Debug, Default, Clone)]
pub struct Usage {
    pub playtime_minutes: Option<u64>,
    pub last_played: Option<u64>,
    pub launch_options: Option<String>,
}

const MAX_LOCALCONFIG_READ_BYTES: u64 = 32 * 1024 * 1024;

fn read_localconfig_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    for dir in path.ancestors().skip(1).take(3) {
        let meta = fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || is_symlink_or_reparse(&meta) {
            return None;
        }
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) || meta.len() > MAX_LOCALCONFIG_READ_BYTES {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let file_meta = file.metadata().ok()?;
    if !file_meta.is_file() || is_symlink_or_reparse(&file_meta) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (file_meta.dev(), file_meta.ino()) != (meta.dev(), meta.ino()) {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_LOCALCONFIG_READ_BYTES + 1).read_to_end(&mut bytes).ok()?;
    ((bytes.len() as u64) <= MAX_LOCALCONFIG_READ_BYTES).then_some(bytes)
}

/// Per-app playtime and launch options from `userdata/<account>/config/localconfig.vdf`.
/// Read-only and resilient to BOMs or unrelated non-UTF-8 keys.
pub fn playtime(root: &Path, account_id: u32) -> HashMap<AppId, Usage> {
    if account_id == 0 {
        return HashMap::new();
    }
    let path = root
        .join("userdata")
        .join(account_id.to_string())
        .join("config")
        .join("localconfig.vdf");
    let Some(bytes) = read_localconfig_bytes(&path) else { return HashMap::new() };
    parse_playtime(&bytes)
}

fn unique_localconfig_value<'a>(obj: &'a vdf::Obj, name: &str) -> Option<&'a vdf::Value> {
    let mut rows = obj.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name));
    let (_, value) = rows.next()?;
    rows.next().is_none().then_some(value)
}

fn unique_history_number(obj: &vdf::Obj, name: &str) -> Option<u64> {
    unique_localconfig_value(obj, name)?.as_str()?.trim().parse().ok()
}

fn parse_playtime(bytes: &[u8]) -> HashMap<AppId, Usage> {
    let Some((text, was_lossy)) = steam_settings::decode_vdf_lossy_checked(bytes) else {
        return HashMap::new();
    };
    let Ok(doc) = vdf::parse(&text) else { return HashMap::new() };
    let path = ["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"];
    let Some(apps) = doc.path(&path) else { return HashMap::new(); };
    // Existing LaunchOptions handling is unchanged. Personal numeric facts
    // require an unambiguous path, canonical AppID and unique numeric keys.
    let unique_apps = path.into_iter().try_fold(&doc, |obj, name|
        unique_localconfig_value(obj, name)?.as_obj());
    let mut counts = HashMap::<AppId, usize>::new();
    if let Some(history) = unique_apps {
        for (key, _) in history.iter() {
            if let Ok(id) = key.parse::<AppId>() {
                *counts.entry(id).or_default() += 1;
            }
        }
    }
    apps.iter()
        .filter_map(|(id, v)| {
            let app_id: AppId = id.parse().ok()?;
            if app_id == 0 || id != app_id.to_string().as_str() {
                return None;
            }
            let o = v.as_obj()?;
            let launch_options = o
                .str("LaunchOptions")
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains('\0') && (!was_lossy || !s.contains('\u{FFFD}')))
                .map(String::from);
            Some((
                app_id,
                Usage {
                    playtime_minutes: (counts.get(&app_id) == Some(&1))
                        .then(|| unique_history_number(o, "Playtime")).flatten(),
                    last_played: (counts.get(&app_id) == Some(&1))
                        .then(|| unique_history_number(o, "LastPlayed")).flatten().filter(|&t| t > 0),
                    launch_options,
                },
            ))
        })
        .collect()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_app_launch_options(text: &str, app_id: AppId) -> Option<String> {
    fn unique<'a>(obj: &'a vdf::Obj, name: &str) -> Option<&'a vdf::Value> {
        let mut rows = obj.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let (_, value) = rows.next()?;
        rows.next().is_none().then_some(value)
    }

    if app_id == 0 { return None; }
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = vdf::parse(body).ok()?;
    let apps = ["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"]
        .into_iter().try_fold(&doc, |obj, name| unique(obj, name)?.as_obj())?;
    let mut rows = apps.iter().filter(|(key, _)| key.parse::<AppId>() == Ok(app_id));
    let (key, row) = rows.next()?;
    if key != app_id.to_string().as_str() || rows.next().is_some() { return None; }
    let raw = unique(row.as_obj()?, "LaunchOptions")?.as_str()?;
    (raw.len() <= 2048 && !raw.trim().is_empty() && !raw.contains('\0')).then(|| raw.to_owned())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_app_launch_options_from_bytes(bytes: &[u8], app_id: AppId) -> Option<String> {
    let (text, was_lossy) = steam_settings::decode_vdf_lossy_checked(bytes)?;
    let raw = exact_app_launch_options(&text, app_id)?;
    (!was_lossy || !raw.contains('\u{FFFD}')).then_some(raw)
}

/// Read only the exact account's AppID LaunchOptions at native spawn time.
/// This is not a launch authorization. The caller must project only its validated field.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn read_steam_app_launch_options(root: &Path, account: u32, app_id: AppId) -> Option<String> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::io::Read;
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

    const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
    if account == 0 || app_id == 0 || !root.is_absolute() || root.parent().is_none() {
        return None;
    }

    unsafe extern "C" { fn geteuid() -> u32; }
    // SAFETY: geteuid takes no arguments and has no memory or I/O side effects.
    let uid = unsafe { geteuid() };
    let safe_dir = |dir: &fs::File| dir.metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == uid && m.mode() & 0o022 == 0
    });
    let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = fs::File::from(open("/", dir_flags, Mode::empty()).ok()?);
    for part in root.components() {
        match part {
            Component::RootDir => (),
            Component::Normal(name) => {
                dir = fs::File::from(openat(&dir, name, dir_flags, Mode::empty()).ok()?);
            }
            _ => return None,
        }
    }
    if !safe_dir(&dir) { return None; }
    let account = account.to_string();
    for part in ["userdata", account.as_str(), "config"] {
        dir = fs::File::from(openat(&dir, part, dir_flags, Mode::empty()).ok()?);
        if !safe_dir(&dir) { return None; }
    }

    // Pin the entry without opening a symlink, FIFO or device for I/O.
    let entry = fs::File::from(openat(
        &dir, "localconfig.vdf", OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty(),
    ).ok()?);
    let meta = entry.metadata().ok()?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0
        || meta.nlink() != 1 || meta.len() > MAX_CONFIG_BYTES
    {
        return None;
    }
    let stamp = |m: &fs::Metadata| (
        m.dev(), m.ino(), m.uid(), m.mode(), m.nlink(), m.len(),
        m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(),
    );
    let file = fs::File::open(format!("/proc/self/fd/{}", entry.as_raw_fd())).ok()?;
    if stamp(&file.metadata().ok()?) != stamp(&meta) { return None; }
    let mut bytes = Vec::new();
    (&file).take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != meta.len() || stamp(&file.metadata().ok()?) != stamp(&meta) {
        return None;
    }
    exact_app_launch_options_from_bytes(&bytes, app_id)
}

/// Open a folder in the system file browser.
pub fn open_folder(path: &Path) {
    if let Err(e) = open::that_detached(path) {
        tracing::error!("failed to open {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_app_launch_options_rejects_duplicate_hierarchy_and_rows() {
        let doc = |apps: &str| format!(
            "\"UserLocalConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"apps\" {{ {apps} }} }} }} }} }}"
        );
        let good = r#""553420" { "LaunchOptions" "VELA_NPUSR=fixture %command%" }"#;
        assert_eq!(exact_app_launch_options(&doc(good), 553420).as_deref(), Some("VELA_NPUSR=fixture %command%"));
        assert!(exact_app_launch_options(&doc(good), 42).is_none());
        assert!(exact_app_launch_options(&doc(&format!("{good} {good}")), 553420).is_none());
        assert!(exact_app_launch_options(&doc(&format!("{good} \"0553420\" {{}}")), 553420).is_none());
        let duplicate_option = r#""553420" { "LaunchOptions" "one" "launchoptions" "two" }"#;
        assert!(exact_app_launch_options(&doc(duplicate_option), 553420).is_none());
        let doc = doc(good);
        assert!(exact_app_launch_options(&format!("{doc}\n{doc}"), 553420).is_none());
        assert!(exact_app_launch_options(&doc, 0).is_none());
    }

    #[test]
    fn rejects_unsafe_installdir_in_appmanifest() {
        let lib = std::env::temp_dir().join(format!("sir-local-manifest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&lib);
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common")).unwrap();

        for (idx, bad) in ["..", ".", "", "../outside", "a/b", r"a\b", "C:evil", "/etc", "CON", "trailing."].iter().enumerate() {
            assert!(!is_valid_folder_name(bad), "accepted {bad:?}");
            let id = 1000 + idx as u32;
            let state = vdf::Obj::default()
                .with("appid", id.to_string())
                .with("name", format!("Bad {idx}"))
                .with("installdir", *bad)
                .with("StateFlags", "4");
            let doc = vdf::Obj::default().with_obj("AppState", state);
            fs::write(apps.join(format!("appmanifest_{id}.acf")), vdf::write(&doc)).unwrap();
        }
        let good = "\"AppState\"\n{\n\t\"appid\"\t\"2000\"\n\t\"name\"\t\"Good Game\"\n\t\"installdir\"\t\"Good Game\"\n\t\"StateFlags\"\t\"4\"\n}\n";
        fs::write(apps.join("appmanifest_2000.acf"), good).unwrap();

        let games = scan_library(&lib);
        assert_eq!(games.len(), 1, "unsafe installdir entries were not rejected: {games:?}");
        assert_eq!(games[0].app_id, 2000);
        assert_eq!(games[0].install_dir, apps.join("common").join("Good Game"));
        let _ = fs::remove_dir_all(&lib);
    }

    fn write_manifest(apps: &Path, id: u32, name: &str, folder: &str, size: u64) {
        let state = vdf::Obj::default()
            .with("appid", id.to_string())
            .with("name", name)
            .with("installdir", folder)
            .with("StateFlags", "4")
            .with("SizeOnDisk", size.to_string());
        let doc = vdf::Obj::default().with_obj("AppState", state);
        fs::write(apps.join(format!("appmanifest_{id}.acf")), vdf::write(&doc)).unwrap();
    }

    #[test]
    fn scans_soundtracks_from_music_and_games_from_common() {
        let lib = std::env::temp_dir().join(format!("sir-local-music-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&lib);
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common").join("Game One")).unwrap();
        fs::create_dir_all(apps.join("music").join("Game One Soundtrack")).unwrap();
        write_manifest(&apps, 1000, "Game One", "Game One", 4096);
        write_manifest(&apps, 2000, "Game One Soundtrack", "Game One Soundtrack", 1024);
        // A manifest without an actual directory keeps its previous game row.
        write_manifest(&apps, 3000, "Missing Content", "Missing Content", 8192);

        let mut games = scan_library(&lib);
        games.sort_by_key(|g| g.app_id);
        assert_eq!(games.len(), 3);

        let game = games.iter().find(|g| g.app_id == 1000).unwrap();
        assert_eq!(game.install_dir, apps.join("common").join("Game One"));
        assert_eq!(install_kind(game), "game");
        assert!(!is_soundtrack(game));

        let soundtrack = games.iter().find(|g| g.app_id == 2000).unwrap();
        assert_eq!(soundtrack.install_dir, apps.join("music").join("Game One Soundtrack"));
        assert_eq!(install_kind(soundtrack), MUSIC_KIND);
        assert!(is_soundtrack(soundtrack));
        assert!(soundtrack.install_dir.is_dir(), "the soundtrack must point at its real directory");

        let missing = games.iter().find(|g| g.app_id == 3000).unwrap();
        assert_eq!(missing.install_dir, apps.join("common").join("Missing Content"));
        assert_eq!(install_kind(missing), "game");

        let summary = summarize_installed(&games);
        assert_eq!(summary.games, 2);
        assert_eq!(summary.soundtracks, 1);
        assert_eq!(summary.game_bytes, 4096 + 8192);
        assert_eq!(summary.soundtrack_bytes, 1024);
        assert_eq!(summary.bytes(), 4096 + 8192 + 1024);
        assert_eq!(summary.total(), 3);

        // Ownership scans still see every manifest, including soundtracks, at
        // the directory where its content really lives.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let owned = move_owners(&lib).unwrap();
            assert_eq!(owned.len(), 3);
            assert!(owned.iter().any(|g| g.app_id == 2000 && is_soundtrack(g)));
        }

        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn common_directory_stays_authoritative_when_music_directory_exists_too() {
        let lib = std::env::temp_dir().join(format!("sir-local-music-priority-{}", std::process::id()));
        let _ = fs::remove_dir_all(&lib);
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common").join("Same Name")).unwrap();
        fs::create_dir_all(apps.join("music").join("Same Name")).unwrap();
        write_manifest(&apps, 4000, "Same Name", "Same Name", 2048);

        let rows = scan_library(&lib);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].install_dir, apps.join("common").join("Same Name"));
        assert!(!is_soundtrack(&rows[0]));
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn w52_personal_projection_never_inherits_device_acf_even_with_empty_usage() {
        let row = |app_id, library: &str, timestamp| InstalledGame {
            app_id, name: "fixture".into(), install_dir: PathBuf::from(library).join("common"),
            library: PathBuf::from(library), size_on_disk: 321, last_updated: Some(99),
            last_update_bytes: Some(12), last_played: Some(timestamp), playtime_minutes: None,
            state: InstallState::Installed,
        };
        let raw = vec![row(7, "/fixture/A", 200), row(7, "/fixture/B", 210), row(8, "/fixture/A", 220)];
        let mut a = raw.clone();
        let usage_a = HashMap::from([(8, Usage { playtime_minutes: Some(0), last_played: None, launch_options: None })]);
        let device = project_personal_history(&mut a, Some(&usage_a), Some(400));
        assert_eq!(device.iter().map(|x| x.unix_seconds).collect::<Vec<_>>(), vec![200, 210, 220]);
        assert_eq!(device[0].library, raw[0].library);
        assert_ne!(device[0].install_dir, device[1].install_dir);
        assert_eq!((a[0].last_played, a[0].playtime_minutes), (None, None));
        assert_eq!((a[1].last_played, a[1].playtime_minutes), (None, None));
        assert_eq!((a[2].last_played, a[2].playtime_minutes), (None, Some(0)));
        assert_eq!((a[0].size_on_disk, a[0].last_updated, a[0].last_update_bytes, a[0].state),
            (321, Some(99), Some(12), InstallState::Installed));
        // The other account has its own independently read source, never A's
        // snapshot nor whichever device-wide copy was most recently used.
        let mut b = raw.clone();
        let usage_b = HashMap::from([
            (7, Usage { playtime_minutes: Some(50), last_played: Some(300), launch_options: None }),
            (8, Usage { playtime_minutes: Some(20), last_played: Some(401), launch_options: None }),
        ]);
        assert_eq!(project_personal_history(&mut b, Some(&usage_b), Some(400)), device);
        assert_eq!((b[0].last_played, b[1].last_played), (Some(300), Some(300)));
        assert_eq!((b[2].last_played, b[2].playtime_minutes), (None, Some(20)));
        let mut unavailable = raw.clone();
        project_personal_history(&mut unavailable, None, Some(400));
        assert!(unavailable.iter().all(|g| g.last_played.is_none() && g.playtime_minutes.is_none()));
        let mut clock_unknown = raw.clone();
        project_personal_history(&mut clock_unknown, Some(&usage_b), None);
        assert_eq!((clock_unknown[0].last_played, clock_unknown[0].playtime_minutes), (None, Some(50)));
    }

    #[test]
    fn w52_history_owner_and_localconfig_rows_require_one_exact_source() {
        let owner = model::account_to_steam_id(42);
        let other = model::account_to_steam_id(43);
        let account = |steam_id, most_recent| LocalAccount {
            steam_id, most_recent, account_name: String::new(), persona_name: String::new(), last_login: None,
        };
        assert_eq!(selected_local_history_owner(&[account(owner, true), account(other, false)]), Some(owner));
        assert_eq!(selected_local_history_owner(&[account(other, false), account(owner, false)]), Some(other));
        assert_eq!(selected_local_history_owner(&[account(owner, true), account(other, true)]), None);
        assert_eq!(selected_local_history_owner(&[account(owner, true), account(owner, false)]), None);
        assert_eq!(selected_local_history_owner(&[]), None);
        let make = |rows: &str| format!("\"UserLocalConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"apps\" {{ {rows} }} }} }} }} }}");
        let rows = make(r#""7" {"Playtime" "0" "LastPlayed" "0"} "8" {"Playtime" "12" "LastPlayed" "300"}"#);
        let data = parse_playtime(rows.as_bytes());
        assert_eq!((data[&7].playtime_minutes, data[&7].last_played), (Some(0), None));
        assert_eq!((data[&8].playtime_minutes, data[&8].last_played), (Some(12), Some(300)));
        assert!(parse_playtime(b"\"UserLocalConfigStore\" {").is_empty());
        let dup = make(r#""7" {"Playtime" "0" "LastPlayed" "400"} "07" {"LastPlayed" "500"} "8" {"Playtime" "12" "lastplayed" "300" "LastPlayed" "400"}"#);
        let data = parse_playtime(dup.as_bytes());
        assert_eq!((data[&7].playtime_minutes, data[&7].last_played), (None, None));
        assert_eq!((data[&8].playtime_minutes, data[&8].last_played), (Some(12), None));
        let duplicated_path = format!("{rows} {rows}");
        let data = parse_playtime(duplicated_path.as_bytes());
        assert!(data.values().all(|v| v.playtime_minutes.is_none() && v.last_played.is_none()));
    }

    #[test]
    fn reads_launch_options_from_localconfig() {
        let root = std::env::temp_dir().join(format!("sir-local-launchopts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let cfg = root.join("userdata").join("42").join("config");
        fs::create_dir_all(&cfg).unwrap();
        let vdf_text = concat!(
            "\"UserLocalConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"apps\"\n\t\t\t\t{\n",
            "\t\t\t\t\t\"2552430\"\n\t\t\t\t\t{\n",
            "\t\t\t\t\t\t\"Playtime\"\t\"120\"\n",
            "\t\t\t\t\t\t\"LaunchOptions\"\t\"WINEDLLOVERRIDES=\\\"dinput8=n,b;dbghelp=n,b\\\" %COMMAND%\"\n",
            "\t\t\t\t\t}\n",
            "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n",
            "\t\t\t\t\t\t\"LaunchOptions\"\t\"   \"\n",
            "\t\t\t\t\t}\n",
            "\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n",
        );
        fs::write(cfg.join("localconfig.vdf"), vdf_text).unwrap();

        let map = playtime(&root, 42);
        let kh = map.get(&2552430).expect("KH entry");
        assert_eq!(kh.playtime_minutes, Some(120));
        assert_eq!(kh.launch_options.as_deref(), Some(r#"WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" %COMMAND%"#));
        assert_eq!(map.get(&400).and_then(|u| u.launch_options.as_deref()), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_updates_stale_mount_in_place_by_contentid() {
        let base = std::env::temp_dir().join(format!("sir-local-sync-remount-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Steam");
        let mounted_lib = base.join("sdb1").join("SteamLibrary");
        let stale_lib = base.join("usb-unmounted").join("SteamLibrary");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(mounted_lib.join("steamapps")).unwrap();

        fs::write(
            mounted_lib.join("libraryfolder.vdf"),
            "\"libraryfolder\"\n{\n\t\"contentid\"\t\t\"493018040229869730\"\n\t\"label\"\t\t\"\"\n}\n",
        )
        .unwrap();

        let vdf_path = |p: &Path| p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let initial = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"111\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"\"\n\t\t\"contentid\"\t\t\"493018040229869730\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"346010\"\t\t\"6992189761\"\n\t\t}}\n\t}}\n}}\n",
            vdf_path(&root),
            vdf_path(&stale_lib),
        );
        fs::write(root.join("steamapps/libraryfolders.vdf"), &initial).unwrap();
        fs::write(root.join("config/libraryfolders.vdf"), &initial).unwrap();

        let changed = sync_steam_library_folders(&root, std::slice::from_ref(&mounted_lib)).unwrap();
        assert!(changed);

        for rel in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let doc = read_vdf(&root.join(rel)).unwrap();
            let lf = doc.obj("libraryfolders").unwrap();
            assert_eq!(lf.0.len(), 2, "should update in place rather than duplicate");
            let entry1 = lf.obj("1").unwrap();
            assert_eq!(entry1.str("path"), Some(mounted_lib.to_string_lossy().as_ref()));
            assert_eq!(entry1.str("contentid"), Some("493018040229869730"));
            assert_eq!(entry1.obj("apps").and_then(|a| a.str("346010")), Some("6992189761"));
        }

        // Running again is a no-op.
        assert!(!sync_steam_library_folders(&root, std::slice::from_ref(&mounted_lib)).unwrap());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_appends_new_library_without_clobbering_existing() {
        let base = std::env::temp_dir().join(format!("sir-local-sync-append-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Steam");
        let existing_lib = base.join("lib1");
        let new_lib = base.join("lib2");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(existing_lib.join("steamapps")).unwrap();
        fs::create_dir_all(new_lib.join("steamapps")).unwrap();

        let vdf_path = |p: &Path| p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let initial = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"111\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"222\"\n\t}}\n}}\n",
            vdf_path(&root),
            vdf_path(&existing_lib),
        );
        fs::write(root.join("steamapps/libraryfolders.vdf"), &initial).unwrap();

        assert!(sync_steam_library_folders(&root, std::slice::from_ref(&new_lib)).unwrap());
        let doc = read_vdf(&root.join("steamapps/libraryfolders.vdf")).unwrap();
        let lf = doc.obj("libraryfolders").unwrap();
        assert_eq!(lf.0.len(), 3);
        assert_eq!(lf.obj("1").and_then(|e| e.str("path")), Some(existing_lib.to_string_lossy().as_ref()));
        assert_eq!(lf.obj("2").and_then(|e| e.str("path")), Some(new_lib.to_string_lossy().as_ref()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extracts_library_from_install_dir() {
        assert_eq!(
            library_of_install_dir(Path::new("/mnt/sdb1/SteamLibrary/steamapps/common/Besiege")),
            Some(PathBuf::from("/mnt/sdb1/SteamLibrary"))
        );
        assert_eq!(
            library_of_install_dir(Path::new("/mnt/sdb1/SteamLibrary/steamapps/music/Album OST")),
            Some(PathBuf::from("/mnt/sdb1/SteamLibrary"))
        );
        assert_eq!(library_of_install_dir(Path::new("/tmp/some/other/dir")), None);
    }

    fn music_test_row(lib: &Path, folder: &str) -> InstalledGame {
        InstalledGame {
            app_id: 7000,
            name: "Soundtrack".into(),
            install_dir: lib.join("steamapps").join("common").join(folder),
            library: lib.to_path_buf(),
            size_on_disk: 2048,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn app_classification_combines_pics_kind_and_music_copies() {
        // PICS music wins even when the manifest row fell back to common.
        assert!(app_is_soundtrack(Some("music"), false));
        assert!(app_is_soundtrack(Some("MUSIC"), false));
        // Offline / missing PICS: any real music copy is the fallback.
        assert!(app_is_soundtrack(None, true));
        assert!(!app_is_soundtrack(None, false));
        // A normal game is still a game.
        assert!(!app_is_soundtrack(Some("game"), false));
    }

    #[test]
    fn summarize_installed_uses_the_supplied_app_classification() {
        let lib = Path::new("/fixture");
        let row = music_test_row(lib, "Same Name");
        // The row's path is common (collision), but the app is PICS music.
        let soundtrack = summarize_installed_with([&row], |_| app_is_soundtrack(Some("music"), false));
        assert_eq!(soundtrack.games, 0);
        assert_eq!(soundtrack.soundtracks, 1);
        assert_eq!(soundtrack.soundtrack_bytes, 2048);
        assert_eq!(soundtrack.bytes(), 2048);
        let game = summarize_installed_with([&row], |_| false);
        assert_eq!(game.games, 1);
        assert_eq!(game.soundtracks, 0);
        assert_eq!(game.game_bytes, 2048);
    }

    #[test]
    fn music_content_dir_resolves_only_a_real_music_folder() {
        let base = std::env::temp_dir().join(format!("sir-local-music-content-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let common = base.join("steamapps/common/Same Name");
        let music = base.join("steamapps/music/Same Name");
        fs::create_dir_all(&common).unwrap();
        fs::create_dir_all(&music).unwrap();
        let row = music_test_row(&base, "Same Name");

        // Same-named game directory in common: only the music app resolves the audio folder.
        assert_eq!(music_content_dir(&row, true), Some(music.clone()));
        assert_eq!(music_content_dir(&row, false), None);

        // A music-path row is already the real audio directory.
        let mut audio = row.clone();
        audio.install_dir = music.clone();
        assert_eq!(music_content_dir(&audio, false), Some(music.clone()));

        // Missing music content is never "downloaded", even for an owned music app.
        fs::remove_dir_all(&music).unwrap();
        assert_eq!(music_content_dir(&row, true), None);
        assert_eq!(music_content_dir(&audio, false), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn music_config_in_manifest_resolves_music_dir_and_depot_size_fallback() {
        let lib = std::env::temp_dir().join(format!("sir-local-music-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&lib);
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common").join("Shared Title")).unwrap();
        fs::create_dir_all(apps.join("music").join("Shared Title")).unwrap();

        let manifest = concat!(
            "\"AppState\"\n{\n",
            "\t\"appid\"\t\"8100\"\n",
            "\t\"name\"\t\"Shared Title Soundtrack\"\n",
            "\t\"installdir\"\t\"Shared Title\"\n",
            "\t\"StateFlags\"\t\"4\"\n",
            "\t\"SizeOnDisk\"\t\"0\"\n",
            "\t\"UserConfig\"\n\t{\n\t\t\"additional_audio_formats\"\t\"flac\"\n\t}\n",
            "\t\"InstalledDepots\"\n\t{\n",
            "\t\t\"8101\"\n\t\t{\n\t\t\t\"manifest\"\t\"1\"\n\t\t\t\"size\"\t\"1500\"\n\t\t}\n",
            "\t\t\"8102\"\n\t\t{\n\t\t\t\"manifest\"\t\"2\"\n\t\t\t\"size\"\t\"2500\"\n\t\t}\n",
            "\t}\n",
            "}\n",
        );
        fs::write(apps.join("appmanifest_8100.acf"), manifest).unwrap();

        let rows = scan_library(&lib);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].install_dir, apps.join("music").join("Shared Title"));
        assert!(is_soundtrack(&rows[0]));
        assert_eq!(rows[0].size_on_disk, 4000);
        let _ = fs::remove_dir_all(&lib);
    }

    fn temp_path(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("sir-local-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn dual_drive_separates_soundtracks_from_playable_games() {
        let base = temp_path("dual-drive-separation");
        let internal = base.join("internal-btrfs").join("Steam");
        let sd = base.join("sdcard").join("SteamLibrary");
        let internal_apps = internal.join("steamapps");
        let sd_apps = sd.join("steamapps");

        fs::create_dir_all(internal_apps.join("common").join("Playable Game")).unwrap();
        fs::create_dir_all(internal_apps.join("music").join("Internal Album")).unwrap();
        fs::create_dir_all(internal_apps.join("common").join("Cross Drive Name")).unwrap();
        fs::create_dir_all(sd_apps.join("common").join("SD Game")).unwrap();
        fs::create_dir_all(sd_apps.join("music").join("SD Album")).unwrap();
        fs::create_dir_all(sd_apps.join("music").join("Cross Drive Name")).unwrap();
        // A same-named soundtrack folder on the SD card must not reclassify the
        // internal game or satisfy its music lookup.
        fs::create_dir_all(sd_apps.join("music").join("Playable Game")).unwrap();

        write_manifest(&internal_apps, 1000, "Playable Game", "Playable Game", 5000);
        write_manifest(&internal_apps, 1001, "Internal Album", "Internal Album", 700);
        write_manifest(&internal_apps, 1002, "Cross Drive Name", "Cross Drive Name", 100);
        write_manifest(&sd_apps, 2000, "SD Game", "SD Game", 3000);
        write_manifest(&sd_apps, 2001, "SD Album", "SD Album", 900);
        write_manifest(&sd_apps, 2002, "Cross Drive Name", "Cross Drive Name", 200);

        let internal_rows = scan_library(&internal);
        let sd_rows = scan_library(&sd);
        assert_eq!(internal_rows.len(), 3);
        assert_eq!(sd_rows.len(), 3);

        let internal_game = internal_rows.iter().find(|g| g.app_id == 1000).unwrap();
        assert_eq!(internal_game.install_dir, internal_apps.join("common").join("Playable Game"));
        assert_eq!(install_kind(internal_game), "game");
        assert!(!is_soundtrack(internal_game));

        // Cross-drive folder-name collision: each manifest resolves inside its
        // own library.
        let internal_cross = internal_rows.iter().find(|g| g.app_id == 1002).unwrap();
        assert_eq!(internal_cross.install_dir, internal_apps.join("common").join("Cross Drive Name"));
        assert_eq!(install_kind(internal_cross), "game");

        let internal_album = internal_rows.iter().find(|g| g.app_id == 1001).unwrap();
        assert_eq!(internal_album.install_dir, internal_apps.join("music").join("Internal Album"));
        assert_eq!(install_kind(internal_album), MUSIC_KIND);

        let sd_game = sd_rows.iter().find(|g| g.app_id == 2000).unwrap();
        assert_eq!(sd_game.install_dir, sd_apps.join("common").join("SD Game"));
        assert_eq!(install_kind(sd_game), "game");

        let sd_album = sd_rows.iter().find(|g| g.app_id == 2001).unwrap();
        assert_eq!(sd_album.install_dir, sd_apps.join("music").join("SD Album"));
        assert_eq!(install_kind(sd_album), MUSIC_KIND);
        assert!(is_soundtrack(sd_album));

        let sd_cross = sd_rows.iter().find(|g| g.app_id == 2002).unwrap();
        assert_eq!(sd_cross.install_dir, sd_apps.join("music").join("Cross Drive Name"));
        assert_eq!(install_kind(sd_cross), MUSIC_KIND);

        let all: Vec<InstalledGame> = internal_rows.iter().chain(sd_rows.iter()).cloned().collect();
        let summary = summarize_installed(&all);
        assert_eq!(summary.games, 3);
        assert_eq!(summary.soundtracks, 3);
        assert_eq!(summary.game_bytes, 5000 + 100 + 3000);
        assert_eq!(summary.soundtrack_bytes, 700 + 900 + 200);
        assert_eq!(summary.total(), 6);

        // Music lookup stays inside the row's own library and never hops drives.
        assert_eq!(music_content_dir(internal_game, true), None);
        assert_eq!(library_of_install_dir(&internal_game.install_dir), Some(internal.clone()));
        assert_eq!(library_of_install_dir(&sd_album.install_dir), Some(sd.clone()));
        assert_eq!(music_content_dir(sd_album, false), Some(sd_apps.join("music").join("SD Album")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn duplicate_appid_on_two_drives_is_deterministic_and_keeps_both_records() {
        let base = temp_path("duplicate-appid");
        let internal = base.join("internal-btrfs").join("Steam");
        let sd = base.join("sdcard").join("SteamLibrary");
        for (lib, size) in [(&internal, 1111u64), (&sd, 2222u64)] {
            let apps = lib.join("steamapps");
            fs::create_dir_all(&apps).unwrap();
            if lib == &sd {
                fs::create_dir_all(apps.join("common").join("Duplicated")).unwrap();
            }
            write_manifest(&apps, 500, "Duplicated", "Duplicated", size);
        }

        // A missing content directory does not invalidate the ACF scan.
        let (internal_rows, internal_complete) = scan_rows(&internal, false);
        let (sd_rows, sd_complete) = scan_rows(&sd, false);
        assert!(internal_complete && sd_complete);
        assert_eq!(internal_rows.len(), 1);
        assert_eq!(sd_rows.len(), 1);
        let internal_row = internal_rows[0].clone();
        let sd_row = sd_rows[0].clone();
        assert_eq!(internal_row.app_id, 500);
        assert_eq!(sd_row.app_id, 500);
        assert_eq!(internal_row.library, internal);
        assert_eq!(sd_row.library, sd);
        assert_eq!(internal_row.size_on_disk, 1111);
        assert_eq!(sd_row.size_on_disk, 2222);

        let check_prefer_sd = |internal_candidate: &InstalledGame| {
            for (first, second) in [
                (internal_candidate, &sd_row),
                (&sd_row, internal_candidate),
            ] {
                let (primary, all) = merge_installations(vec![first.clone(), second.clone()]);
                assert_eq!(primary.len(), 1);
                assert_eq!(primary[0].app_id, 500);
                assert_eq!(primary[0].install_dir, sd_row.install_dir);
                assert_eq!(primary[0].size_on_disk, 2222);
                assert_eq!(all.len(), 2);
                assert_eq!(all[0].install_dir, internal_candidate.install_dir);
                assert_eq!(all[1].install_dir, sd_row.install_dir);
            }
        };

        // An installed ACF alone must not let the lexically first copy win.
        assert_eq!(internal_row.state, InstallState::Installed);
        assert!(!internal_row.install_dir.exists());
        check_prefer_sd(&internal_row);

        // A real directory without an installed state is not enough either.
        fs::create_dir_all(&internal_row.install_dir).unwrap();
        let mut downloading = internal_row.clone();
        downloading.state = InstallState::Downloading;
        check_prefer_sd(&downloading);

        // Both full copies tie: input order must not change the primary winner,
        // and every physical copy remains in the full installation list.
        let forward = merge_installations(vec![internal_row.clone(), sd_row.clone()]);
        let reverse = merge_installations(vec![sd_row.clone(), internal_row.clone()]);
        assert_eq!(forward.0.len(), 1);
        assert_eq!(reverse.0.len(), 1);
        assert_eq!(forward.0[0].app_id, 500);
        assert_eq!(reverse.0[0].app_id, 500);
        assert_eq!(forward.0[0].library, internal);
        assert_eq!(reverse.0[0].library, internal, "resolution must not depend on input order");
        assert_eq!(forward.0[0].size_on_disk, 1111);

        for (_, all) in [&forward, &reverse] {
            assert_eq!(all.len(), 2);
            assert!(all.iter().any(|g| g.app_id == 500 && g.library == internal && g.size_on_disk == 1111));
            assert!(all.iter().any(|g| g.app_id == 500 && g.library == sd && g.size_on_disk == 2222));
        }

        // Other apps survive and sort case-insensitively alongside the deduped row.
        let mut other = sd_row.clone();
        other.app_id = 400;
        other.name = "alpha".into();
        let mut zeta = internal_row.clone();
        zeta.app_id = 600;
        zeta.name = "Zeta".into();
        let (primary, all) = merge_installations(vec![zeta, other, internal_row, sd_row]);
        assert_eq!(primary.iter().map(|g| g.app_id).collect::<Vec<_>>(), vec![400, 500, 600]);
        assert_eq!(all.len(), 4);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_sd_library_is_skipped_without_touching_internal_state() {
        let base = temp_path("missing-sd-library");
        let root = base.join("Steam");
        let root_apps = root.join("steamapps");
        let missing_sd = base.join("mnt").join("sdcard").join("SteamLibrary");
        fs::create_dir_all(root_apps.join("common").join("Internal Game")).unwrap();
        write_manifest(&root_apps, 1000, "Internal Game", "Internal Game", 4096);

        let vdf_path = |p: &Path| p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let vdf_text = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"111\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"SD card\"\n\t\t\"contentid\"\t\t\"222\"\n\t}}\n}}\n",
            vdf_path(&root),
            vdf_path(&missing_sd),
        );
        fs::write(root_apps.join("libraryfolders.vdf"), &vdf_text).unwrap();

        assert!(!missing_sd.exists());
        let libs = library_folders(&root).unwrap();
        assert_eq!(libs, vec![root.clone()], "unmounted SD library must be skipped without panicking");

        // Scanning an unmounted library is a graceful empty, incomplete scan.
        assert!(scan_library(&missing_sd).is_empty());
        let (rows, complete) = scan_rows(&missing_sd, true);
        assert!(rows.is_empty());
        assert!(!complete);

        // Internal library state stays intact and fully scannable.
        let internal_rows = scan_library(&root);
        assert_eq!(internal_rows.len(), 1);
        assert_eq!(internal_rows[0].app_id, 1000);
        assert_eq!(internal_rows[0].library, root);
        assert_eq!(internal_rows[0].install_dir, root_apps.join("common").join("Internal Game"));
        let (owned_rows, complete) = scan_rows(&root, true);
        assert_eq!(owned_rows.len(), 1);
        assert!(complete);

        // Syncing only an unmounted path is a no-op and leaves the VDF intact.
        assert!(!sync_steam_library_folders(&root, &[missing_sd.clone()]).unwrap());
        assert_eq!(fs::read_to_string(root_apps.join("libraryfolders.vdf")).unwrap(), vdf_text);
        assert!(vdf_text.contains(&vdf_path(&missing_sd)));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn corrupt_and_truncated_manifests_are_skipped_resiliently() {
        let lib = temp_path("corrupt-manifest");
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common").join("Good Game")).unwrap();
        write_manifest(&apps, 1000, "Good Game", "Good Game", 8192);

        // Truncated VDF: unterminated string/object.
        fs::write(
            apps.join("appmanifest_1001.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1001\"\n\t\"installdir\"\t\"Truncated",
        )
        .unwrap();
        // Empty file and a valid VDF without AppState.
        fs::write(apps.join("appmanifest_1002.acf"), "").unwrap();
        fs::write(apps.join("appmanifest_1003.acf"), "\"LibraryFolders\"\n{\n\t\"0\"\t\t\"0\"\n}\n").unwrap();
        // Garbage and invalid UTF-8 bytes.
        fs::write(apps.join("appmanifest_1004.acf"), "this is not a vdf manifest {{{{\n").unwrap();
        fs::write(apps.join("appmanifest_1005.acf"), [0xff, 0xfe, 0x00, 0x41, 0x42]).unwrap();
        // Syntactically valid manifests with missing appid / unsafe installdir.
        fs::write(
            apps.join("appmanifest_1006.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\"No AppId\"\n\t\"installdir\"\t\"No AppId\"\n}\n",
        )
        .unwrap();
        fs::write(
            apps.join("appmanifest_1007.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1007\"\n\t\"name\"\t\"Unsafe\"\n\t\"installdir\"\t\"../escape\"\n}\n",
        )
        .unwrap();

        // Normal scan keeps the valid manifest and never panics on corrupt ones.
        let rows = scan_library(&lib);
        assert_eq!(rows.len(), 1, "corrupt manifests leaked rows: {rows:?}");
        assert_eq!(rows[0].app_id, 1000);
        assert_eq!(rows[0].install_dir, apps.join("common").join("Good Game"));
        assert_eq!(rows[0].size_on_disk, 8192);

        // Ownership scans flag the library as incomplete so callers can warn
        // instead of silently losing data, while still returning valid rows.
        let (owned, complete) = scan_rows(&lib, true);
        assert_eq!(owned.len(), 1);
        assert!(!complete);

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(move_owners(&lib).is_err());

        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn sync_libraryfolders_fails_closed_on_corrupt_or_truncated_existing_vdf_without_clobbering() {
        let base = temp_path("sync-zero-destruction");
        let root = base.join("Steam");
        let extra = base.join("SDCard");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(extra.join("steamapps")).unwrap();

        let steamapps_vdf = root.join("steamapps/libraryfolders.vdf");
        let config_vdf = root.join("config/libraryfolders.vdf");
        let valid_mirror = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"111\"\n\t}}\n}}\n",
            root.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
        );

        for damaged in [
            b"".as_slice(),
            b"\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\"truncated",
            b"\"WrongRoot\"\n{\n\t\"k\"\t\"v\"\n}\n",
            &[0xFF, 0xFE, 0x00, 0x41],
            b"\"libraryfolders\"\n{\n\t\"0\"\t\"bad\0nul\"\n}\n",
        ] {
            // Case 1: steamapps/libraryfolders.vdf is damaged while config/libraryfolders.vdf is valid.
            fs::write(&steamapps_vdf, damaged).unwrap();
            fs::write(&config_vdf, &valid_mirror).unwrap();
            let err = sync_steam_library_folders(&root, std::slice::from_ref(&extra)).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(fs::read(&steamapps_vdf).unwrap(), damaged, "damaged steamapps VDF was overwritten!");
            assert_eq!(fs::read_to_string(&config_vdf).unwrap(), valid_mirror, "config mirror was altered!");

            // Case 2: steamapps/libraryfolders.vdf is valid while config/libraryfolders.vdf is damaged.
            fs::write(&steamapps_vdf, &valid_mirror).unwrap();
            fs::write(&config_vdf, damaged).unwrap();
            let err = sync_steam_library_folders(&root, std::slice::from_ref(&extra)).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(fs::read_to_string(&steamapps_vdf).unwrap(), valid_mirror);
            assert_eq!(fs::read(&config_vdf).unwrap(), damaged, "damaged config VDF was overwritten!");

            // Zero temp files left behind in either directory.
            assert_eq!(fs::read_dir(root.join("steamapps")).unwrap().count(), 1);
            assert_eq!(fs::read_dir(root.join("config")).unwrap().count(), 1);
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_libraryfolders_preserves_utf8_bom_sibling_sections_and_existing_apps() {
        let base = temp_path("sync-bom-siblings");
        let root = base.join("Steam");
        let lib1 = base.join("Lib1");
        let lib2 = base.join("Lib2");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(lib1.join("steamapps")).unwrap();
        fs::create_dir_all(lib2.join("steamapps")).unwrap();

        let esc = |p: &Path| p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let initial = format!(
            "\u{feff}\"CustomMeta\"\n{{\n\t\"Marker\"\t\t\"keep-me\"\n}}\n\"libraryfolders\"\n{{\n\t\"TimeNextStatsReport\"\t\t\"1700000000\"\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"contentid\"\t\t\"100\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"553420\"\t\t\"123456\"\n\t\t}}\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"MicroSD\"\n\t\t\"contentid\"\t\t\"200\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"730\"\t\t\"999999\"\n\t\t}}\n\t}}\n}}\n",
            esc(&root),
            esc(&lib1),
        );
        let path = root.join("steamapps/libraryfolders.vdf");
        fs::write(&path, &initial).unwrap();

        assert!(sync_steam_library_folders(&root, std::slice::from_ref(&lib2)).unwrap());
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with('\u{feff}'), "UTF-8 BOM must be preserved");
        let doc = read_vdf(&path).unwrap();
        assert_eq!(doc.path(&["CustomMeta"]).and_then(|o| o.str("Marker")), Some("keep-me"));
        let lf = doc.obj("libraryfolders").unwrap();
        assert_eq!(lf.str("TimeNextStatsReport"), Some("1700000000"));
        assert_eq!(lf.obj("0").and_then(|o| o.obj("apps")).and_then(|a| a.str("553420")), Some("123456"));
        assert_eq!(lf.obj("1").and_then(|o| o.str("label")), Some("MicroSD"));
        assert_eq!(lf.obj("1").and_then(|o| o.obj("apps")).and_then(|a| a.str("730")), Some("999999"));
        assert_eq!(lf.obj("2").and_then(|o| o.str("path")), Some(lib2.to_string_lossy().as_ref()));
        assert_eq!(fs::read_dir(root.join("steamapps")).unwrap().count(), 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn localconfig_lossless_roundtrip_for_wine_cellar_emulation_store_command_options() {
        use sha2::{Digest, Sha256};

        let cases: &[(AppId, &str)] = &[
            // Wine Cellar: env vars with semicolons/equals, spaces, parens, wrapper, %command%, quoted args.
            (
                553420,
                r#"WINEPREFIX="/home/armada/.local/share/wine-cellar/prefixes/Trails in the Sky (FC)" WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" DXVK_HUD=fps /usr/libexec/armada/armada-game-launch %command% --lang="zh-CN" --save '/home/armada/Saves/Slot 1 [Main].sav'"#,
            ),
            // Armada Emulation non-Steam high-bit shortcut AppID with spaces, ampersand, brackets, apostrophe.
            (
                0x8000_0042,
                r#"ENABLE_GAMESCOPE_WSI=1 MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% -L "/home/armada/cores/bsnes_libretro.so" "/home/armada/Emulation/roms/snes/Super Mario World (USA) & Yoshi's Island [Rev 1].sfc""#,
            ),
            // Armada Store non-Steam high-bit shortcut AppID with wrapper containing spaces, uppercase %COMMAND%, CJK.
            (
                0xB669_FD2E,
                r#"PROTON_LOG=1 SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0 "/home/armada/My Wrappers/store-launch.sh" --store "GOG & Epic" %COMMAND% --profile '玩家 1 (手柄)' --game-dir "/home/armada/Games/空之轨迹 the 1st""#,
            ),
            // Quoted %command% plus backslash-containing Windows path inside Proton arg.
            (
                2552430,
                r#"PROTON_LOG=1 "%command%" --config "C:\Games\My Game\config.ini""#,
            ),
        ];

        let mut apps_obj = vdf::Obj::default();
        for &(id, opts) in cases {
            let entry = vdf::Obj::default()
                .with("Playtime", "42")
                .with("LastPlayed", "1700000100")
                .with("LaunchOptions", opts);
            apps_obj = apps_obj.with_obj(&id.to_string(), entry);
        }
        let apps_obj = apps_obj.with_obj("0", vdf::Obj::default().with("LaunchOptions", "zero-id"));
        let serialize = |apps| {
            let root_doc = vdf::Obj::default().with_obj(
                "UserLocalConfigStore",
                vdf::Obj::default()
                    .with_obj("friends", vdf::Obj::default().with("PersonaName", "Player One"))
                    .with_obj(
                        "Software",
                        vdf::Obj::default().with_obj(
                            "Valve",
                            vdf::Obj::default().with_obj("Steam", vdf::Obj::default().with_obj("apps", apps)),
                        ),
                    ),
            );
            format!("\u{feff}{}", vdf::write(&root_doc))
        };
        let serialized = serialize(apps_obj.clone());

        let base = temp_path("localconfig-command-rt");
        let cfg = base.join("userdata").join("77").join("config");
        fs::create_dir_all(&cfg).unwrap();
        let path = cfg.join("localconfig.vdf");
        fs::write(&path, serialized.as_bytes()).unwrap();
        let before_sha = Sha256::digest(fs::read(&path).unwrap()).to_vec();

        // Account 0 returns empty and never falls back.
        assert!(playtime(&base, 0).is_empty());

        let loaded = playtime(&base, 77);
        assert!(!loaded.contains_key(&0));
        for &(id, expected) in cases {
            assert_eq!(
                loaded.get(&id).and_then(|u| u.launch_options.as_deref()),
                Some(expected),
                "playtime round-trip mismatch for app {id}"
            );
            assert_eq!(loaded.get(&id).and_then(|u| u.playtime_minutes), Some(42));
            assert_eq!(loaded.get(&id).and_then(|u| u.last_played), Some(1700000100));
        }

        // Exact native spawn lookup round-trips every unambiguous app with a UTF-8 BOM.
        for &(id, expected) in cases {
            assert_eq!(
                exact_app_launch_options(&serialized, id).as_deref(),
                Some(expected),
                "exact_app_launch_options mismatch for app {id}"
            );
            assert_eq!(
                exact_app_launch_options_from_bytes(serialized.as_bytes(), id).as_deref(),
                Some(expected)
            );
        }
        // Read-only guarantee: localconfig.vdf bytes and SHA-256 remain identical.
        let after_bytes = fs::read(&path).unwrap();
        assert_eq!(after_bytes, serialized.as_bytes());
        assert_eq!(Sha256::digest(&after_bytes).as_slice(), before_sha.as_slice());

        // A non-canonical alias makes numeric history and exact launch lookup ambiguous,
        // without clobbering the canonical LaunchOptions or affecting the other apps.
        let duplicate = serialize(apps_obj.with_obj(
            "0553420",
            vdf::Obj::default()
                .with("Playtime", "999")
                .with("LastPlayed", "1800000100")
                .with("LaunchOptions", "spoofed"),
        ));
        fs::write(&path, duplicate.as_bytes()).unwrap();
        let before_sha = Sha256::digest(fs::read(&path).unwrap());
        let duplicate_loaded = playtime(&base, 77);
        assert!(!duplicate_loaded.contains_key(&0));
        for &(id, expected) in cases {
            let usage = &duplicate_loaded[&id];
            assert_eq!(usage.launch_options.as_deref(), Some(expected));
            if id == cases[0].0 {
                assert_eq!((usage.playtime_minutes, usage.last_played), (None, None));
                assert_eq!(exact_app_launch_options(&duplicate, id), None);
                assert_eq!(exact_app_launch_options_from_bytes(duplicate.as_bytes(), id), None);
            } else {
                assert_eq!((usage.playtime_minutes, usage.last_played), (Some(42), Some(1700000100)));
                assert_eq!(exact_app_launch_options(&duplicate, id).as_deref(), Some(expected));
                assert_eq!(exact_app_launch_options_from_bytes(duplicate.as_bytes(), id).as_deref(), Some(expected));
            }
        }
        let after_bytes = fs::read(&path).unwrap();
        assert_eq!(after_bytes, duplicate.as_bytes());
        assert_eq!(Sha256::digest(&after_bytes).as_slice(), before_sha.as_slice());

        // Unrelated non-UTF-8 bytes in friends/PersonaName do not drop valid LaunchOptions,
        // while invalid UTF-8 inside a target app's own LaunchOptions fails closed.
        let mut mixed = vdf::write(&vdf::Obj::default().with_obj(
            "UserLocalConfigStore",
            vdf::Obj::default()
                .with_obj("friends", vdf::Obj::default().with("PersonaName", "X"))
                .with_obj(
                    "Software",
                    vdf::Obj::default().with_obj(
                        "Valve",
                        vdf::Obj::default().with_obj(
                            "Steam",
                            vdf::Obj::default().with_obj(
                                "apps",
                                vdf::Obj::default()
                                    .with_obj(
                                        "553420",
                                        vdf::Obj::default().with("LaunchOptions", cases[0].1),
                                    )
                                    .with_obj(
                                        "999",
                                        vdf::Obj::default().with("LaunchOptions", "BAD_Y %command%"),
                                    ),
                            ),
                        ),
                    ),
                ),
        ))
        .into_bytes();
        let pos_x = mixed.iter().position(|&b| b == b'X').unwrap();
        mixed.splice(pos_x..=pos_x, [0xB0, 0xA1]);
        let pos_y = mixed.windows(5).position(|w| w == b"BAD_Y").unwrap() + 4;
        mixed.splice(pos_y..=pos_y, [0xB0, 0xA1]);
        fs::write(&path, &mixed).unwrap();

        let mixed_map = playtime(&base, 77);
        assert_eq!(mixed_map.get(&553420).and_then(|u| u.launch_options.as_deref()), Some(cases[0].1));
        assert_eq!(mixed_map.get(&999).and_then(|u| u.launch_options.as_deref()), None);
        assert_eq!(exact_app_launch_options_from_bytes(&mixed, 553420).as_deref(), Some(cases[0].1));
        assert_eq!(exact_app_launch_options_from_bytes(&mixed, 999), None);

        // UTF-16 LE BOM localconfig.vdf also reads LaunchOptions cleanly.
        let plain_vdf = vdf::write(&vdf::Obj::default().with_obj(
            "UserLocalConfigStore",
            vdf::Obj::default().with_obj(
                "Software",
                vdf::Obj::default().with_obj(
                    "Valve",
                    vdf::Obj::default().with_obj(
                        "Steam",
                        vdf::Obj::default().with_obj(
                            "apps",
                            vdf::Obj::default().with_obj(
                                "553420",
                                vdf::Obj::default().with("LaunchOptions", cases[0].1),
                            ),
                        ),
                    ),
                ),
            ),
        ));
        let mut utf16_le = vec![0xFF, 0xFE];
        for u in plain_vdf.encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&path, &utf16_le).unwrap();
        assert_eq!(
            playtime(&base, 77).get(&553420).and_then(|u| u.launch_options.as_deref()),
            Some(cases[0].1)
        );
        assert_eq!(exact_app_launch_options_from_bytes(&utf16_le, 553420).as_deref(), Some(cases[0].1));

        // Truncated/corrupt localconfig.vdf fails resiliently without panicking or mutating.
        let truncated = b"\"UserLocalConfigStore\" { \"Software\" { \"Valve\" { \"Steam\" { \"apps\" { \"553420\"";
        fs::write(&path, truncated).unwrap();
        assert!(playtime(&base, 77).is_empty());
        assert_eq!(exact_app_launch_options_from_bytes(truncated, 553420), None);
        assert_eq!(fs::read(&path).unwrap(), truncated);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn m30n_manifest_size_rejects_partial_or_overflow_depot_sum() {
        let parse_app = |body: &str| {
            let doc = vdf::parse(body).expect("valid synthetic VDF");
            doc.obj("AppState").expect("AppState object").clone()
        };

        // 1. Complete, arithmetic-safe depot sum succeeds (700 + 300 = 1000).
        let complete_sum = parse_app(
            r#""AppState" {
                "appid" "42"
                "SizeOnDisk" "0"
                "InstalledDepots" {
                    "101" { "manifest" "1" "size" "700" }
                    "102" { "manifest" "2" "size" "300" }
                }
            }"#,
        );
        assert_eq!(manifest_size_on_disk(&complete_sum), 1000);

        // Missing SizeOnDisk with explicit complete depots (including valid explicit 0).
        let missing_size_complete = parse_app(
            r#""AppState" {
                "appid" "42"
                "InstalledDepots" {
                    "101" { "manifest" "1" "size" "700" }
                    "102" { "manifest" "2" "size" "0" }
                }
            }"#,
        );
        assert_eq!(manifest_size_on_disk(&missing_size_complete), 700);

        // 2. Partial depot inventory (depot B missing `size`) must return 0 (Unknown),
        //    never claim depot A's 700 as a complete installation size.
        let partial_missing_size = parse_app(
            r#""AppState" {
                "appid" "42"
                "SizeOnDisk" "0"
                "InstalledDepots" {
                    "101" { "manifest" "1" "size" "700" }
                    "102" { "manifest" "2" }
                }
            }"#,
        );
        assert_eq!(manifest_size_on_disk(&partial_missing_size), 0);

        // 3. Bad depot values, empty tables, non-object rows, duplicate keys, and bad depot IDs -> 0.
        for bad in [
            r#""AppState" { "SizeOnDisk" "0" "InstalledDepots" {} }"#,
            r#""AppState" { "InstalledDepots" {} }"#,
            r#""AppState" { "InstalledDepots" "not-an-obj" }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" "" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" "abc" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" "-5" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" "+300" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" "99999999999999999999999999" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" "700" } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "102" { "size" { "inner" "1" } } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } "101" { "size" "300" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" "size" "300" } } }"#,
            r#""AppState" { "InstalledDepots" { "0" { "size" "700" } } }"#,
            r#""AppState" { "InstalledDepots" { "bad" { "size" "700" } } }"#,
            r#""AppState" { "InstalledDepots" { "101" { "size" "700" } } "InstalledDepots" { "102" { "size" "300" } } }"#,
            r#""AppState" { "SizeOnDisk" "bad" "InstalledDepots" { "101" { "size" "700" } } }"#,
            r#""AppState" { "SizeOnDisk" "-10" "InstalledDepots" { "101" { "size" "700" } } }"#,
            r#""AppState" { "SizeOnDisk" "500" "SizeOnDisk" "600" }"#,
        ] {
            assert_eq!(manifest_size_on_disk(&parse_app(bad)), 0, "must reject: {bad}");
        }

        // 4. Overflowing depot sum must return 0 (Unknown), never saturate to u64::MAX.
        let overflow_one = parse_app(&format!(
            r#""AppState" {{
                "SizeOnDisk" "0"
                "InstalledDepots" {{
                    "101" {{ "size" "{}" }}
                    "102" {{ "size" "1" }}
                }}
            }}"#,
            u64::MAX
        ));
        assert_eq!(manifest_size_on_disk(&overflow_one), 0);

        let overflow_two = parse_app(&format!(
            r#""AppState" {{
                "InstalledDepots" {{
                    "101" {{ "size" "{}" }}
                    "102" {{ "size" "20" }}
                }}
            }}"#,
            u64::MAX - 10
        ));
        assert_eq!(manifest_size_on_disk(&overflow_two), 0);

        // 5. Explicit positive SizeOnDisk still takes precedence even when
        //    InstalledDepots is absent, partial, bad, or overflowing.
        let positive_wins = parse_app(&format!(
            r#""AppState" {{
                "SizeOnDisk" "12345"
                "InstalledDepots" {{
                    "101" {{ "size" "{}" }}
                    "102" {{ "manifest" "2" }}
                }}
            }}"#,
            u64::MAX
        ));
        assert_eq!(manifest_size_on_disk(&positive_wins), 12345);

        // 6. End-to-end parse_manifest / scan_library projection matches manifest_size_on_disk.
        let lib = temp_path("m30n-depot-size-proof");
        let apps = lib.join("steamapps");
        fs::create_dir_all(apps.join("common/PartialApp")).unwrap();
        fs::create_dir_all(apps.join("common/CompleteApp")).unwrap();
        fs::write(
            apps.join("appmanifest_9101.acf"),
            r#""AppState" {
                "appid" "9101"
                "name" "Partial Depot App"
                "installdir" "PartialApp"
                "StateFlags" "4"
                "SizeOnDisk" "0"
                "InstalledDepots" {
                    "91011" { "manifest" "1" "size" "700" }
                    "91012" { "manifest" "2" }
                }
            }"#,
        )
        .unwrap();
        fs::write(
            apps.join("appmanifest_9102.acf"),
            r#""AppState" {
                "appid" "9102"
                "name" "Complete Depot App"
                "installdir" "CompleteApp"
                "StateFlags" "4"
                "SizeOnDisk" "0"
                "InstalledDepots" {
                    "91021" { "manifest" "1" "size" "700" }
                    "91022" { "manifest" "2" "size" "300" }
                }
            }"#,
        )
        .unwrap();
        let scanned = scan_library(&lib);
        let partial_row = scanned.iter().find(|g| g.app_id == 9101).unwrap();
        let complete_row = scanned.iter().find(|g| g.app_id == 9102).unwrap();
        assert_eq!(partial_row.size_on_disk, 0);
        assert_eq!(complete_row.size_on_disk, 1000);
        let _ = fs::remove_dir_all(&lib);
    }
}
