//! Per-visit ARM64 tool picker. Resolve through the launcher's public tool
//! catalog, including legacy aliases. No prefix setup or trial launches.
use super::{AppId, BigPicture, Frame, Id, Rect, Ui, compact_row, compatibility_choices, heading, icons, paint, pos2, vec2, w};
use crate::bigpicture::focus::Place;
use crate::bigpicture::steam_skin::SpPalette;
use client::device_emulation::{self, DeviceEmulationPolicy, DeviceEmulationPreset, DevicePreferenceChange};
use client::runtime_config::{
    AutomaticCompatTool, CompatToolEligibilityError, DiscoveredTool, named_compat_tool_eligibility,
    resolve_automatic_compat_tool,
};
use egui::{Align2, Color32, Stroke, StrokeKind};
use i18n::t;
use local::compat::{self, CompatTool};
use local::odin_storage::{self, LibraryId, StorageError};
use std::path::{Path, PathBuf};

mod catalog;

const SELECTABLE_DEVICE_PRESETS: [DeviceEmulationPreset; 4] = [
    DeviceEmulationPreset::NativeOdin3,
    DeviceEmulationPreset::SteamDeckOled,
    DeviceEmulationPreset::SteamDeckLcd,
    DeviceEmulationPreset::GenericLinuxHandheld,
];

fn device_emulation_notes(preset: DeviceEmulationPreset) -> [Option<&'static str>; 2] {
    [
        Some(t!("Per-game handheld identity override (saved in Aurora JSON only; never modifies Steam VDF and preserves Auto-HDR/LSFG/Vela settings).")),
        (preset == DeviceEmulationPreset::Custom).then(|| t!("This game currently uses a custom device emulation policy; choosing a preset below replaces it.")),
    ]
}

pub(super) fn device_preset_label(preset: DeviceEmulationPreset) -> &'static str {
    match preset {
        DeviceEmulationPreset::NativeOdin3 => t!("Native Odin 3"),
        DeviceEmulationPreset::SteamDeckOled => t!("Steam Deck OLED"),
        DeviceEmulationPreset::SteamDeckLcd => t!("Steam Deck LCD"),
        DeviceEmulationPreset::GenericLinuxHandheld => t!("Generic Linux handheld"),
        DeviceEmulationPreset::Custom => t!("Custom"),
    }
}

#[cfg(test)]
fn load_emulation_preset_at(path: &Path, id: AppId) -> DeviceEmulationPreset {
    device_emulation::persisted_policy_at(path, id).preset
}

// Path-injected fixture; production uses the checked, field-only writer.
#[cfg(test)]
fn save_emulation_preset_at(
    path: &Path,
    id: AppId,
    preset: DeviceEmulationPreset,
) -> std::io::Result<()> {
    if id == 0 {
        return Ok(());
    }
    let mut policy = device_emulation::persisted_policy_at(path, id);
    policy.preset = preset;
    let _ = device_emulation::persist_policy_at(path, id, policy)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Issue {
    Storage,
    Busy,
    Platform,
    Architecture,
    AmbiguousTool,
    Library,
    Global,
    Missing,
    Empty,
    Runtime,
    LauncherNotExecutable,
    EntryNotExecutable,
    Access,
}

// Keep the diagnostic independent of the display language until it is painted.
fn issue_text(issue: Issue) -> &'static str {
    match issue {
        Issue::Storage => t!("Storage changed. Select the library again."),
        Issue::Busy => t!("Busy"),
        Issue::Architecture => t!("Not verified for ARM64"),
        Issue::AmbiguousTool => t!("Ambiguous compatibility tool registration"),
        Issue::Platform => t!("The saved compatibility choice is unavailable for this installation."),
        Issue::Library => t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."),
        Issue::Global => t!("The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game."),
        Issue::Missing => t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."),
        Issue::Empty => t!("No compatible Proton installation was found. Check the library drive and installed tools."),
        Issue::Runtime => t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools."),
        Issue::LauncherNotExecutable => t!("The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility."),
        Issue::EntryNotExecutable => t!("The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version."),
        Issue::Access => t!("Cannot read the compatibility tool or its runtime. Check library permissions and refresh."),
    }
}

fn storage_issue(error: StorageError) -> Issue {
    match error {
        StorageError::Unavailable | StorageError::GameMissing => Issue::Library,
        StorageError::PermissionDenied => Issue::Access,
        _ => Issue::Storage,
    }
}

// Report offline as a constraint on obtaining missing files, not the reason a
// mounted tool is absent. Re-evaluate this from the live session when painting.
fn dependency_notice(issue: Option<Issue>, link: client::Link) -> Option<&'static str> {
    (link == client::Link::Offline && matches!(issue, Some(Issue::Empty | Issue::Runtime)))
        .then(|| t!("Downloads are paused while you're offline. They continue once you're back online."))
}

#[derive(Debug, PartialEq)]
enum Route<'a> {
    Linux,
    WrongBuild,
    Named(&'a str),
    Default,
}

fn route<'a>(choice: Option<&'a str>, native: Option<(bool, bool)>) -> Route<'a> {
    match (choice, native) {
        (None, Some((true, _))) | (Some(client::NATIVE), Some(_)) => Route::Linux,
        (Some(client::NATIVE), None) | (Some(_), Some((_, false))) => Route::WrongBuild,
        (None | Some(client::DEFAULT_PROTON), _) => Route::Default,
        (Some(name), _) => Route::Named(name),
    }
}

// Only the direct entry is executed by Aurora. The container may handle
// its Proton script differently. Mode bits alone never establish success.
fn problem(mode: std::io::Result<Option<u32>>, runtime: bool) -> Option<Issue> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match mode {
        Ok(Some(bits)) if bits & 0o111 != 0 => None,
        Ok(Some(_)) => Some(if runtime { Issue::EntryNotExecutable } else { Issue::LauncherNotExecutable }),
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Some(Issue::Access),
        _ => Some(if runtime { Issue::Runtime } else { Issue::Missing }),
    }
}

// The container entry point can be on a different volume from its Proton
// script. Check the script too, without imposing the direct launcher mode.
fn container_script_issue(script: std::io::Result<bool>, missing: Issue) -> Option<Issue> {
    use std::io::ErrorKind::{NotFound, NotADirectory};
    match script {
        Ok(true) => None,
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Some(Issue::Access),
        _ => Some(missing),
    }
}

// These observations are captured only at the existing open/refresh/review
// boundaries. They identify the exact registered executable and runtime
// being reviewed, not a claim that a game was successfully launched.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FileStamp {
    device: u64, inode: u64, mode: u32, len: u64,
    modified: (i64,i64), changed: (i64,i64),
}

impl FileStamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self { device:meta.dev(), inode:meta.ino(), mode:meta.mode(), len:meta.len(),
            modified:(meta.mtime(),meta.mtime_nsec()), changed:(meta.ctime(),meta.ctime_nsec()) }
    }

    fn read(path:&Path) -> Option<Self> {
        path.metadata().ok().map(|m|Self::of(&m))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ToolWitness {
    key: String,
    app: Option<AppId>,
    directory: PathBuf,
    display: String,
    arm64: bool,
    runtime_app: Option<AppId>,
    script: Option<(PathBuf,FileStamp)>,
    command_args: Vec<String>,
    entry: Option<(PathBuf,FileStamp)>,
    directory_stamp: Option<FileStamp>,
    version_stamp: Option<FileStamp>,
    manifest_stamp: Option<FileStamp>,
}

fn inspect_tool(root:&Path,tool:&CompatTool,missing:Issue) -> (Option<PathBuf>,ToolWitness,Option<Issue>) {
    use std::os::unix::fs::PermissionsExt;
    let runtime_app=tool.runtime_app.filter(|&app|app!=0);
    let runtime=runtime_app.and_then(|app|compat::app_dir(root,app)).map(|p|p.join("_v2-entry-point"));
    // Do not accept the legacy fallback script if the actual tool's
    // declared commandline failed executable confinement validation.
    let command=tool.commandline();
    let script_path=command.as_ref().map(|(p,_)|p.clone());
    let script_meta=script_path.as_ref().map(|p|p.metadata());
    let runtime_meta=runtime.as_ref().map(|p|p.metadata());
    let mode=|meta:&std::io::Result<std::fs::Metadata>|match meta {
        Ok(m)=>Ok(m.is_file().then(||m.permissions().mode())),
        Err(e)=>Err(std::io::Error::from(e.kind())),
    };
    let mut issue=if script_path.is_none() {
        Some(missing)
    } else if runtime_app.is_some() {
        let entry_issue=runtime_meta.as_ref().map_or(Some(Issue::Runtime),|m|problem(mode(m),true));
        entry_issue.or_else(||container_script_issue(match script_meta.as_ref() {
            Some(Ok(m))=>Ok(m.is_file()),
            Some(Err(e))=>Err(std::io::Error::from(e.kind())),
            None=>Ok(false),
        },missing))
    } else {
        script_meta.as_ref().map_or(Some(missing),|m|problem(mode(m),false))
    };
    let witnessed=|path:Option<&PathBuf>,meta:Option<&std::io::Result<std::fs::Metadata>>|
        path.zip(meta.and_then(|m|m.as_ref().ok())).filter(|(_,m)|m.is_file())
            .map(|(p,m)|(p.clone(),FileStamp::of(m)));
    let witness=ToolWitness {
        key:tool.name.clone(),app:tool.app_id,directory:tool.dir.clone(),display:tool.display.clone(),
        arm64:tool.is_arm64(),runtime_app,
        script:witnessed(script_path.as_ref(),script_meta.as_ref()),
        command_args:command.map(|(_,args)|args).unwrap_or_default(),
        entry:witnessed(runtime.as_ref(),runtime_meta.as_ref()),
        directory_stamp:FileStamp::read(&tool.dir),version_stamp:FileStamp::read(&tool.dir.join("version")),
        manifest_stamp:FileStamp::read(&tool.dir.join("toolmanifest.vdf")),
    };
    if issue.is_none() && (witness.script.is_none() || witness.directory_stamp.is_none()
        || (runtime_app.is_some()&&witness.entry.is_none())) {issue=Some(Issue::Missing);}
    (runtime,witness,issue)
}

// Follow the launch resolver's architecture/alias evidence, not a name
// substring or a Proton wrapper found on disk.
fn registration_issue(
    registry: &[DiscoveredTool], tool: &CompatTool, requested: &str, missing: Issue,
) -> Option<Issue> {
    if known_x86_proton(tool.app_id) {
        return Some(Issue::Architecture);
    }
    match named_compat_tool_eligibility(registry, requested, true) {
        Ok(proven) if proven.name.eq_ignore_ascii_case(&tool.name) => None,
        Ok(_) | Err(CompatToolEligibilityError::Ambiguous) => Some(Issue::AmbiguousTool),
        Err(CompatToolEligibilityError::IncompatibleArchitecture) => Some(Issue::Architecture),
        Err(_) => Some(missing),
    }
}

#[cfg(test)]
fn inspect_registration(
    root: &Path, registry: &[DiscoveredTool], tool: &CompatTool, requested: &str, missing: Issue,
) -> (Option<PathBuf>, ToolWitness, Option<Issue>) {
    let admission = registration_issue(registry, tool, requested, missing);
    let (runtime, mut witness, issue) = inspect_tool(root, tool, missing);
    witness.arm64 = admission.is_none();
    (runtime, witness, admission.or(issue))
}

const PAYLOAD_CANDIDATES: [&str; 5] = [
    "files/bin-arm64/wine",
    "files/bin/wine",
    "files/bin/wine64",
    "dist/bin/wine",
    "dist/bin/wine64",
];

fn root_io_issue(err: std::io::Error) -> Issue {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        Issue::Access
    } else {
        Issue::Storage
    }
}

fn dedup_paths(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::new();
    let mut seen = Vec::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen.iter().any(|existing| existing == &key) {
            seen.push(key);
            unique.push(dir);
        }
    }
    unique
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedRoot {
    canonical: PathBuf,
    root_stamp: FileStamp,
    steamapps_stamp: FileStamp,
}

impl ObservedRoot {
    fn capture(root: Option<PathBuf>) -> Result<Self, Issue> {
        let root = root.ok_or(Issue::Storage)?;
        let canonical = std::fs::canonicalize(&root).map_err(root_io_issue)?;
        let root_meta = std::fs::metadata(&canonical).map_err(root_io_issue)?;
        if !root_meta.is_dir() {
            return Err(Issue::Storage);
        }
        let steamapps = canonical.join("steamapps");
        let steamapps_meta = std::fs::metadata(&steamapps).map_err(root_io_issue)?;
        if !steamapps_meta.is_dir() {
            return Err(Issue::Storage);
        }
        Ok(Self {
            canonical,
            root_stamp: FileStamp::of(&root_meta),
            steamapps_stamp: FileStamp::of(&steamapps_meta),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileSeal {
    stamp: FileStamp,
    digest: Option<[u8; 32]>,
}

fn read_file_seal(path: &Path, max_bytes: usize) -> Option<FileSeal> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let Ok(mut file) = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    else {
        return Some(FileSeal { stamp: FileStamp::of(&meta), digest: None });
    };
    let open_meta = file.metadata().ok()?;
    if !open_meta.is_file() {
        return None;
    }
    let stamp = FileStamp::of(&open_meta);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 4096];
    let mut remaining = max_bytes;
    while remaining > 0 {
        let want = remaining.min(buf.len());
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                remaining -= n;
            }
            Err(_) => return Some(FileSeal { stamp, digest: None }),
        }
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Some(FileSeal { stamp, digest: Some(digest) })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirChildSeal {
    name: std::ffi::OsString,
    stamp: Option<FileStamp>,
    vdf: Option<FileSeal>,
    manifest: Option<FileSeal>,
    version: Option<FileSeal>,
    proton: Option<FileSeal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirSeal {
    path: PathBuf,
    stamp: Option<FileStamp>,
    entries: Vec<std::ffi::OsString>,
    children: Vec<DirChildSeal>,
}

impl DirSeal {
    fn capture(path: PathBuf, inspect_tool_children: bool) -> Self {
        let stamp = FileStamp::read(&path);
        let mut entries = std::fs::read_dir(&path)
            .ok()
            .map(|rd| rd.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
            .unwrap_or_default();
        entries.sort();
        let children = if inspect_tool_children {
            entries
                .iter()
                .map(|name| {
                    let child = path.join(name);
                    DirChildSeal {
                        name: name.clone(),
                        stamp: FileStamp::read(&child),
                        vdf: read_file_seal(&child.join("compatibilitytool.vdf"), 64 * 1024),
                        manifest: read_file_seal(&child.join("toolmanifest.vdf"), 64 * 1024),
                        version: read_file_seal(&child.join("version"), 4 * 1024),
                        proton: read_file_seal(&child.join("proton"), 64),
                    }
                })
                .collect()
        } else {
            entries
                .iter()
                .filter(|name| {
                    let s = name.to_string_lossy();
                    s.starts_with("appmanifest_") && s.ends_with(".acf")
                })
                .map(|name| {
                    let child = path.join(name);
                    DirChildSeal {
                        name: name.clone(),
                        stamp: FileStamp::read(&child),
                        vdf: None,
                        manifest: None,
                        version: None,
                        proton: None,
                    }
                })
                .collect()
        };
        Self { path, stamp, entries, children }
    }
}

fn capture_watched_dirs(env: &dyn catalog::CatalogEnv, root: &Path) -> Vec<DirSeal> {
    let mut dirs = Vec::new();
    let libs = dedup_paths(
        std::iter::once(root.to_path_buf())
            .chain(local::library_folders(root).unwrap_or_default()),
    );
    for lib in libs {
        dirs.push(DirSeal::capture(lib.join("steamapps"), false));
    }
    for tool_dir in dedup_paths(env.watched_tool_dirs(root)) {
        dirs.push(DirSeal::capture(tool_dir, true));
    }
    dirs
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EntrySeal {
    dir: PathBuf,
    directory_stamp: Option<FileStamp>,
    script: Option<(PathBuf, Option<FileSeal>)>,
    command_args: Vec<String>,
    version_seal: Option<FileSeal>,
    manifest_seal: Option<FileSeal>,
    vdf_seals: Vec<(PathBuf, Option<FileSeal>)>,
    appmanifest_seal: Option<(PathBuf, Option<FileSeal>)>,
    payload_seals: [Option<FileSeal>; 5],
    runtime_app: Option<AppId>,
    runtime_entry: Option<(PathBuf, Option<FileSeal>)>,
}

impl EntrySeal {
    fn capture(root: &Path, tool: &CompatTool) -> Self {
        let directory_stamp = FileStamp::read(&tool.dir);
        let (script, command_args) = match tool.commandline() {
            Some((path, args)) => {
                let seal = read_file_seal(&path, 64);
                (Some((path, seal)), args)
            }
            None => (None, Vec::new()),
        };
        let version_seal = read_file_seal(&tool.dir.join("version"), 4 * 1024);
        let manifest_seal = read_file_seal(&tool.dir.join("toolmanifest.vdf"), 64 * 1024);
        let vdf_seals = tool
            .dir
            .ancestors()
            .take(3)
            .map(|anc| {
                let p = anc.join("compatibilitytool.vdf");
                let seal = read_file_seal(&p, 64 * 1024);
                (p, seal)
            })
            .collect();
        let appmanifest_seal = tool.app_id.and_then(|app_id| {
            let steamapps = tool.dir.parent()?.parent()?;
            let path = steamapps.join(format!("appmanifest_{app_id}.acf"));
            let seal = read_file_seal(&path, 64 * 1024);
            Some((path, seal))
        });
        let payload_seals = PAYLOAD_CANDIDATES.map(|rel| read_file_seal(&tool.dir.join(rel), 64));
        let runtime_app = tool.runtime_app.filter(|&app| app != 0);
        let runtime_entry = runtime_app.and_then(|app| compat::app_dir(root, app)).map(|p| {
            let entry = p.join("_v2-entry-point");
            let seal = read_file_seal(&entry, 64);
            (entry, seal)
        });
        Self {
            dir: tool.dir.clone(),
            directory_stamp,
            script,
            command_args,
            version_seal,
            manifest_seal,
            vdf_seals,
            appmanifest_seal,
            payload_seals,
            runtime_app,
            runtime_entry,
        }
    }

    fn still_current(&self, root: &Path) -> bool {
        if FileStamp::read(&self.dir) != self.directory_stamp {
            return false;
        }
        if !self.script.as_ref().is_none_or(|(p, s)| &read_file_seal(p, 64) == s) {
            return false;
        }
        if read_file_seal(&self.dir.join("version"), 4 * 1024) != self.version_seal
            || read_file_seal(&self.dir.join("toolmanifest.vdf"), 64 * 1024) != self.manifest_seal
        {
            return false;
        }
        if !self.vdf_seals.iter().all(|(p, s)| &read_file_seal(p, 64 * 1024) == s) {
            return false;
        }
        if !self.appmanifest_seal.as_ref().is_none_or(|(p, s)| &read_file_seal(p, 64 * 1024) == s) {
            return false;
        }
        if !PAYLOAD_CANDIDATES
            .iter()
            .zip(&self.payload_seals)
            .all(|(rel, s)| &read_file_seal(&self.dir.join(rel), 64) == s)
        {
            return false;
        }
        let current_runtime = self
            .runtime_app
            .and_then(|app| compat::app_dir(root, app))
            .map(|p| {
                let entry = p.join("_v2-entry-point");
                let seal = read_file_seal(&entry, 64);
                (entry, seal)
            });
        current_runtime == self.runtime_entry
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogRevision {
    root: ObservedRoot,
    library_folders_seal: Option<FileSeal>,
    config_vdf_seal: Option<FileSeal>,
    watched_dirs: Vec<DirSeal>,
    entries: Vec<EntrySeal>,
}

impl CatalogRevision {
    fn publish_still_current(&self, env: &dyn catalog::CatalogEnv) -> bool {
        let Ok(root) = ObservedRoot::capture(env.steam_root()) else {
            return false;
        };
        if root != self.root {
            return false;
        }
        let library_folders_seal =
            read_file_seal(&root.canonical.join("steamapps").join("libraryfolders.vdf"), 64 * 1024);
        let config_vdf_seal =
            read_file_seal(&root.canonical.join("config").join("config.vdf"), 256 * 1024);
        if library_folders_seal != self.library_folders_seal
            || config_vdf_seal != self.config_vdf_seal
            || capture_watched_dirs(env, &root.canonical) != self.watched_dirs
        {
            return false;
        }
        self.entries.iter().all(|seal| seal.still_current(&root.canonical))
    }
}

fn arm64_alias_app_id(name: &str) -> Option<AppId> {
    match name.to_ascii_lowercase().as_str() {
        "proton11_arm64" | "proton_11_arm64" | "proton-11-arm64" | "proton_11-arm64" => Some(4_628_740),
        "proton_experimental_arm64"
        | "proton_experimental-arm64"
        | "proton-experimental-arm64"
        | "protonexperimental_arm64" => Some(4_427_310),
        _ => None,
    }
}

fn is_auto_proton_candidate(tool: &CompatTool, canon_dir: &Path) -> bool {
    if tool.is_android_runtime() {
        return false;
    }
    if tool.app_id.is_some() {
        return true;
    }
    let oslist = tool.from_oslist();
    if !oslist.is_empty() && !oslist.iter().any(|os| os == "windows") {
        return false;
    }
    std::fs::canonicalize(tool.dir.join("proton"))
        .is_ok_and(|p| p.starts_with(canon_dir) && p.is_file())
}

struct ObservedEntry {
    tool: CompatTool,
    canon_dir: PathBuf,
    canon_script: PathBuf,
    runtime: Option<PathBuf>,
    witness: ToolWitness,
    tool_issue: Option<Issue>,
    auto_proton_candidate: bool,
    seal: EntrySeal,
}

impl ObservedEntry {
    fn inspect(root: &Path, tool: CompatTool) -> Result<Self, Issue> {
        let (runtime, witness, tool_issue) = inspect_tool(root, &tool, Issue::Missing);
        if tool_issue != Some(Issue::Access)
            && (witness.directory_stamp.is_none() || witness.script.is_none())
        {
            return Err(Issue::Storage);
        }
        let canon_dir = std::fs::canonicalize(&tool.dir).map_err(root_io_issue)?;
        let canon_script = match &witness.script {
            Some((path, _)) => std::fs::canonicalize(path).map_err(root_io_issue)?,
            None => PathBuf::new(),
        };
        let auto_proton_candidate = is_auto_proton_candidate(&tool, &canon_dir);
        let seal = EntrySeal::capture(root, &tool);
        Ok(Self {
            tool,
            canon_dir,
            canon_script,
            runtime,
            witness,
            tool_issue,
            auto_proton_candidate,
            seal,
        })
    }

    fn project(
        &self,
        registry: &[DiscoveredTool],
        requested: &str,
        missing: Issue,
    ) -> (Option<PathBuf>, ToolWitness, Option<Issue>) {
        let admission = registration_issue(registry, &self.tool, requested, missing);
        let mut witness = self.witness.clone();
        witness.arm64 = admission.is_none();
        (self.runtime.clone(), witness, admission.or(self.tool_issue))
    }
}

fn build_inventory_indices(entries: &[ObservedEntry]) -> Vec<usize> {
    let mut indices: Vec<usize> = Vec::new();
    let mut seen_builtin_dirs: Vec<&Path> = Vec::new();
    let mut seen_custom_specs: Vec<(&Path, &Path, &[String])> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let dup_name = indices
            .iter()
            .any(|&i| entries[i].tool.name.eq_ignore_ascii_case(&entry.tool.name));
        if let Some(app_id) = entry.tool.app_id {
            let dup_id = indices.iter().any(|&i| entries[i].tool.app_id == Some(app_id));
            let dup_dir = seen_builtin_dirs.iter().any(|&d| d == entry.canon_dir.as_path());
            if dup_id || dup_name || dup_dir {
                continue;
            }
            seen_builtin_dirs.push(entry.canon_dir.as_path());
            seen_custom_specs.push((entry.canon_dir.as_path(), entry.canon_script.as_path(), &[]));
            indices.push(idx);
        } else {
            let spec = (
                entry.canon_dir.as_path(),
                entry.canon_script.as_path(),
                entry.witness.command_args.as_slice(),
            );
            let dup_spec = !entry.canon_script.as_os_str().is_empty()
                && seen_custom_specs.iter().any(|existing| existing == &spec);
            if dup_name || dup_spec {
                continue;
            }
            if !entry.canon_script.as_os_str().is_empty() {
                seen_custom_specs.push(spec);
            }
            indices.push(idx);
        }
    }
    indices
}

// One read-only catalog observation proves root, watched directories, config,
// candidates, registry evidence and tool witnesses belong to one revision.
// Saved, default, catalog list and unavailable review are all pure projections.
struct CatalogObservation {
    mapped: Option<String>,
    registry: Vec<DiscoveredTool>,
    entries: Vec<ObservedEntry>,
    inventory_indices: Vec<usize>,
    revision: CatalogRevision,
}

impl CatalogObservation {
    fn capture(env: &dyn catalog::CatalogEnv, id: AppId) -> Result<Self, Issue> {
        let root_before = ObservedRoot::capture(env.steam_root())?;
        let library_folders_before = read_file_seal(
            &root_before.canonical.join("steamapps").join("libraryfolders.vdf"),
            64 * 1024,
        );
        let config_vdf_before =
            read_file_seal(&root_before.canonical.join("config").join("config.vdf"), 256 * 1024);
        let mapped_before = compat::mapped_tool(&root_before.canonical, id).map(|(name, _)| name);
        let watched_before = capture_watched_dirs(env, &root_before.canonical);

        let candidates = env.discover_candidates(&root_before.canonical);
        #[cfg(test)]
        env.after_discover(&root_before.canonical);

        let mut entries = Vec::with_capacity(candidates.len());
        for tool in &candidates {
            entries.push(ObservedEntry::inspect(&root_before.canonical, tool.clone())?);
        }
        #[cfg(test)]
        env.after_inspect(&root_before.canonical);

        let registry = client::runtime_config::wine_cellar_catalog_from_candidates(candidates).tools;
        #[cfg(test)]
        env.after_registry(&root_before.canonical);

        let root_after = ObservedRoot::capture(env.steam_root())?;
        if root_after != root_before {
            return Err(Issue::Storage);
        }
        let library_folders_after = read_file_seal(
            &root_after.canonical.join("steamapps").join("libraryfolders.vdf"),
            64 * 1024,
        );
        let config_vdf_after =
            read_file_seal(&root_after.canonical.join("config").join("config.vdf"), 256 * 1024);
        let mapped_after = compat::mapped_tool(&root_after.canonical, id).map(|(name, _)| name);
        let watched_after = capture_watched_dirs(env, &root_after.canonical);
        if library_folders_after != library_folders_before
            || config_vdf_after != config_vdf_before
            || mapped_after != mapped_before
            || watched_after != watched_before
        {
            return Err(Issue::Storage);
        }
        let mut entry_seals = Vec::with_capacity(entries.len());
        for entry in &entries {
            let after = EntrySeal::capture(&root_after.canonical, &entry.tool);
            if after != entry.seal {
                return Err(Issue::Storage);
            }
            entry_seals.push(after);
        }
        let inventory_indices = build_inventory_indices(&entries);
        let revision = CatalogRevision {
            root: root_before,
            library_folders_seal: library_folders_before,
            config_vdf_seal: config_vdf_before,
            watched_dirs: watched_before,
            entries: entry_seals,
        };
        Ok(Self {
            mapped: mapped_before,
            registry,
            entries,
            inventory_indices,
            revision,
        })
    }

    fn inventory_entries(&self) -> impl Iterator<Item = &ObservedEntry> {
        self.inventory_indices.iter().map(|&idx| &self.entries[idx])
    }

    fn find_entry(&self, name: &str) -> Option<&ObservedEntry> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.inventory_entries()
            .find(|entry| entry.tool.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                let id = arm64_alias_app_id(name).or_else(|| name.parse().ok())?;
                self.inventory_entries().find(|entry| entry.tool.app_id == Some(id))
            })
    }

    fn default_entry(&self) -> Option<&ObservedEntry> {
        // Mirror the launcher's legacy numeric lookup with this visit's frozen
        // inventory. Only a missing numeric registration may use this alias;
        // a direct or ambiguous registration is left for the shared resolver.
        let mapped = self.mapped.as_deref().map(|mapped| {
            if !mapped.is_empty() && mapped.bytes().all(|byte| byte.is_ascii_digit())
                && named_compat_tool_eligibility(&self.registry, mapped, false)
                    == Err(CompatToolEligibilityError::NotInstalled)
            {
                self.find_entry(mapped).map_or(mapped, |entry| entry.tool.name.as_str())
            } else {
                mapped
            }
        });
        let (selected, fallback) = match resolve_automatic_compat_tool(&self.registry, mapped, true)? {
            AutomaticCompatTool::SteamMapping(tool) => (tool, false),
            AutomaticCompatTool::RankedFallback(tool) => (tool, true),
        };
        // Resolve the chosen identity, not a display label or the next row.
        // Keep the existing local Proton witness for ranked defaults; if the
        // launch choice has no witnessed row, report unavailable, not a
        // different tool. ObservedEntry::project still checks files and access.
        self.inventory_entries().find(|entry| {
            entry.tool.name.eq_ignore_ascii_case(&selected.name)
                && (!fallback || entry.auto_proton_candidate)
        })
    }

    fn check(&self, source: Source, choice: Option<String>, global: Option<&str>) -> Check {
        let mut result = Check {
            choice,
            tool: None,
            runtime: None,
            witness: None,
            linux: false,
            issue: None,
            source: None,
        };
        let request = route(result.choice.as_deref(), source.native);
        result.source = Some(source);
        match request {
            Route::Linux => result.linux = true,
            Route::WrongBuild => result.issue = Some(Issue::Platform),
            Route::Default | Route::Named(_) => {
                let (name, missing) = match request {
                    Route::Named(name) => (Some(name), Issue::Missing),
                    _ if global.is_some() => (global, Issue::Global),
                    _ => (None, Issue::Empty),
                };
                let entry = match name {
                    Some(name) => self.find_entry(name),
                    None => self.default_entry(),
                };
                if let Some(entry) = entry {
                    let requested = name.unwrap_or(&entry.tool.name);
                    let (runtime, witness, issue) = entry.project(&self.registry, requested, missing);
                    result.runtime = runtime;
                    result.witness = Some(witness);
                    result.issue = issue;
                    result.tool = Some(entry.tool.clone());
                } else {
                    result.issue = Some(missing);
                }
            }
        }
        result
    }

    fn catalog_rows(&self, source: &Source) -> Vec<CatalogChoice> {
        let mut seen = std::collections::HashSet::new();
        let rows: Vec<_> = self
            .inventory_entries()
            .filter(|entry| {
                !matches!(entry.tool.name.as_str(), "" | client::NATIVE | client::DEFAULT_PROTON)
                    && safe_tool_label(&entry.tool.name).is_some()
                    && seen.insert(entry.tool.name.to_ascii_lowercase())
            })
            .map(|entry| {
                let (runtime, witness, issue) =
                    entry.project(&self.registry, &entry.tool.name, Issue::Missing);
                let label = catalog_label(&entry.tool, witness.arm64);
                CatalogChoice {
                    check: Check {
                        choice: Some(entry.tool.name.clone()),
                        tool: Some(entry.tool.clone()),
                        runtime,
                        witness: Some(witness),
                        linux: false,
                        issue,
                        source: Some(source.clone()),
                    },
                    label,
                }
            })
            .collect();
        finish_catalog_rows(rows)
    }
}

fn check_without_catalog(source: Result<Source, Issue>, choice: Option<String>) -> Check {
    let mut result = Check {
        choice,
        tool: None,
        runtime: None,
        witness: None,
        linux: false,
        issue: None,
        source: None,
    };
    let source = match source {
        Ok(source) => source,
        Err(error) => {
            result.issue = Some(error);
            return result;
        }
    };
    match route(result.choice.as_deref(), source.native) {
        Route::Linux => {
            result.source = Some(source);
            result.linux = true;
        }
        Route::WrongBuild => {
            result.source = Some(source);
            result.issue = Some(Issue::Platform);
        }
        Route::Default | Route::Named(_) => {
            result.issue = Some(Issue::Storage);
        }
    }
    result
}

#[derive(Clone, Debug, PartialEq)]
struct Check {
    choice: Option<String>,
    tool: Option<CompatTool>,
    runtime: Option<PathBuf>,
    witness: Option<ToolWitness>,
    linux: bool,
    issue: Option<Issue>,
    source: Option<Source>,
}

impl Check {
    fn read(id: AppId, source: Result<Source, Issue>, choice: Option<String>) -> Self {
        Self::read_with_env(id, source, choice, &catalog::LIVE_CATALOG_ENV, client::proton_override)
    }

    fn read_with_env(
        id: AppId,
        source: Result<Source, Issue>,
        choice: Option<String>,
        env: &dyn catalog::CatalogEnv,
        global_choice: impl FnOnce() -> Option<String>,
    ) -> Self {
        let source = match source {
            Ok(source) => source,
            Err(error) => return check_without_catalog(Err(error), choice),
        };
        match route(choice.as_deref(), source.native) {
            Route::Linux | Route::WrongBuild => check_without_catalog(Ok(source), choice),
            Route::Default | Route::Named(_) => {
                let global = global_choice();
                match CatalogObservation::capture(env, id) {
                    Ok(obs) => obs.check(source, choice, global.as_deref()),
                    Err(issue) => Check {
                        choice,
                        tool: None,
                        runtime: None,
                        witness: None,
                        linux: false,
                        issue: Some(issue),
                        source: None,
                    },
                }
            }
        }
    }

    fn matches(&self, key: Option<&str>) -> bool {
        match self.choice.as_deref() {
            None => key.is_none(),
            Some(saved @ (client::NATIVE | client::DEFAULT_PROTON)) => key == Some(saved),
            Some(saved) => key.is_some_and(|k| k.eq_ignore_ascii_case(self.tool.as_ref().map_or(saved, |t| t.name.as_str()))),
        }
    }

    fn unchanged(&self, fresh: &Self, saved: &Option<String>, current: &Option<String>) -> bool {
        self.can_apply() && saved == current && self == fresh
    }

    fn can_reset_pin(&self) -> bool {
        // Resetting an already automatic or globally inherited selection cannot
        // restore a missing runtime, a detached library or denied access.
        self.choice.is_some() && (matches!(self.issue, Some(Issue::Missing | Issue::Architecture | Issue::AmbiguousTool))
            || (self.issue == Some(Issue::Platform) && self.source.is_some()))
    }

    fn reset_still_current(&self, fresh: &Self, current: &Option<String>) -> bool {
        self.can_reset_pin() && self.choice == *current && self == fresh && fresh.source.is_some()
    }

    fn prefer_choice(&self, choice: Option<&str>) -> bool {
        if self.can_reset_pin() { return false; } // The visible Reset row owns initial focus.
        if self.issue.is_some() { return choice.is_none(); }
        choice.is_none() || self.matches(choice)
    }

    fn can_apply(&self) -> bool {
        // Resetting a stale pin remains possible without a mounted tool.
        self.issue.is_none() || (self.choice.is_none() && self.source.is_some())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ApplyReview {
    Changed,
    Rechecked,
    Failed,
    Saved,
}

fn apply_review(
    draft: &Check, fresh: &Check, saved: &Option<String>, current: &Option<String>,
    save: impl FnOnce() -> bool,
) -> ApplyReview {
    if !draft.unchanged(fresh, saved, current) {
        ApplyReview::Changed
    } else if save() {
        ApplyReview::Saved
    } else {
        ApplyReview::Failed
    }
}

/// The unavailable review has a read-only recheck action, not a hidden
/// apply. A fresh tool becoming available does not authorize saving it.
fn review_secondary(
    draft: &Check, fresh: &Check, saved: &Option<String>, current: &Option<String>,
    save: impl FnOnce() -> bool,
) -> ApplyReview {
    if !draft.can_apply() {
        ApplyReview::Rechecked
    } else {
        apply_review(draft, fresh, saved, current, save)
    }
}

#[derive(Clone)]
struct CatalogChoice {
    check:Check,
    label:String,
}

fn safe_tool_label(raw:&str)->Option<String>{
    let diagnostic=client::format_missing_compat_tool(raw);
    client::missing_compat_tool_name(&diagnostic).map(str::to_owned)
}

fn known_x86_proton(app: Option<AppId>) -> bool {
    matches!(app, Some(1_493_710 | 4_628_710))
}

// Catalog keys are not labels. A known x86 registration never acquires the
// ARM64 name of another version. Unknown architecture is not guessed.
fn catalog_label(tool:&CompatTool,arm64:bool)->String {
    let key=safe_tool_label(&tool.name).unwrap_or_else(||t!("Unavailable").into());
    let mut label=safe_tool_label(&tool.display).unwrap_or_else(||key.clone());
    let marker=|s:&str|{let s=s.to_ascii_lowercase();s.contains("arm64")||s.contains("aarch64")};
    if known_x86_proton(tool.app_id) {
        if marker(&label){label=key.clone();}
        label.push_str(" (x86-64)");
    } else if arm64 && !marker(&label) {
        label.push_str(" (ARM64)");
    }
    label
}

#[cfg(test)]
fn catalog_rows(
    root: &Path, source: &Source, tools: Vec<CompatTool>, registry: &[DiscoveredTool],
) -> Vec<CatalogChoice> {
    let mut seen=std::collections::HashSet::new();
    let rows:Vec<_>=tools.into_iter().filter(|tool|
        !matches!(tool.name.as_str(),""|client::NATIVE|client::DEFAULT_PROTON)
        && safe_tool_label(&tool.name).is_some() && seen.insert(tool.name.to_ascii_lowercase()))
        .map(|tool|{
            let (runtime, witness, issue) =
                inspect_registration(root, registry, &tool, &tool.name, Issue::Missing);
            let label=catalog_label(&tool,witness.arm64);
            CatalogChoice{check:Check{choice:Some(tool.name.clone()),tool:Some(tool),runtime,
                witness:Some(witness),linux:false,issue,source:Some(source.clone())},label}
        }).collect();
    finish_catalog_rows(rows)
}

fn finish_catalog_rows(mut rows:Vec<CatalogChoice>)->Vec<CatalogChoice>{
    let mut counts=std::collections::HashMap::new();
    for row in &rows {*counts.entry(row.label.clone()).or_insert(0usize)+=1;}
    let mut duplicate_indices: Vec<_> = (0..rows.len())
        .filter(|&i| counts[&rows[i].label] > 1)
        .collect();
    duplicate_indices.sort_by(|&a, &b| rows[a].check.choice.cmp(&rows[b].check.choice));
    let mut assigned = std::collections::HashSet::new();
    for idx in duplicate_indices {
        let row = &mut rows[idx];
        let Some(key) = row.check.choice.as_deref() else { continue; };
        // A tool may already advertise the decorated title. Preserve raw
        // titles, and pick a deterministic free label without changing keys.
        let stem = format!("{} ({key})", row.label);
        let mut label = stem.clone();
        let mut suffix = 2;
        while counts.contains_key(&label) || !assigned.insert(label.clone()) {
            label = format!("{stem} [{suffix}]");
            suffix += 1;
        }
        row.label = label;
    }
    let rank = |r: &CatalogChoice| (
        r.check.issue.is_some(), !r.check.witness.as_ref().is_some_and(|w| w.arm64),
    );
    let mut families = std::collections::HashMap::<_, Vec<_>>::new();
    for (index, row) in rows.iter().enumerate() {
        if let Some(key) = row.check.choice.as_deref() {
            let (family, version) = catalog_version(key);
            if !version.is_empty() {
                families.entry((rank(row), family)).or_default().push((index, version));
            }
        }
    }
    // Reorder only the slots already occupied by this family and rank.
    // Discovery order remains unchanged for unrelated tools.
    let mut order: Vec<_> = (0..rows.len()).collect();
    for versions in families.values_mut() {
        let slots: Vec<_> = versions.iter().map(|(index, _)| *index).collect();
        versions.sort_by(|(_, a), (_, b)| b.cmp(a));
        for (slot, (index, _)) in slots.into_iter().zip(versions.iter()) {
            order[*index] = slot;
        }
    }
    let mut indexed: Vec<_> = rows.into_iter().enumerate().collect();
    indexed.sort_by_key(|(index, row)| (rank(row), order[*index]));
    indexed.into_iter().map(|(_, row)| row).collect()
}

fn catalog_version(key: &str) -> (String, Vec<(usize, &str)>) {
    let mut family = String::new();
    let mut version = Vec::new();
    // Registration keys, not labels, establish families and remain unchanged.
    let mut start = 0;
    while start < key.len() {
        let digits = key.as_bytes()[start].is_ascii_digit();
        let end = key.as_bytes()[start..].iter()
            .position(|byte| byte.is_ascii_digit() != digits)
            .map_or(key.len(), |offset| start + offset);
        let run = &key[start..end];
        if digits {
            family.push('\0'); // A registration key cannot itself contain NUL.
            let significant = run.trim_start_matches('0');
            version.push((significant.len(), significant));
        } else {
            family.push_str(&run.to_ascii_lowercase());
        }
        start = end;
    }
    (family, version)
}

fn catalog_focus_id(visit:Id,choice:Option<&str>,witness:Option<&ToolWitness>)->Id {
    visit.with(("choice",choice,witness))
}

#[derive(Clone, Copy)]
enum AuxReturn {
    Preset(DeviceEmulationPreset),
    VirtualController,
}

#[derive(Clone)]
struct Picker {
    visit: Id,
    first_frame: u64,
    seen_frame: u64,
    review_opened: u64,
    opener: Option<Id>,
    review_scroll: f32,
    saved: Check,
    catalog: Vec<CatalogChoice>,
    automatic_check: Check,
    default_check: Option<Check>,
    draft: Option<Check>,
    changed: bool,
    save_failed: bool,
    device_error: bool,
    aux_return: Option<AuxReturn>,
    dependency_visit: Id,
    draft_dependency: Option<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShownCheck {
    Automatic,
    Default,
    Catalog(usize),
}

struct PickerRowView {
    choice: Option<String>,
    label: String,
    item: Id,
    selected: bool,
    shown: Option<ShownCheck>,
    work: RuntimeWork,
    unavailable: bool,
    status: String,
}

struct PickerListView {
    warning: Option<String>,
    reset_id: Option<Id>,
    summary: String,
    dependency_notice: Option<&'static str>,
    rows: Vec<PickerRowView>,
    preferred: Option<Id>,
    refresh_id: Id,
}

impl Picker {
    fn from_snapshot(
        visit: Id,
        frame: u64,
        job: &catalog::Job,
        snapshot: catalog::Snapshot,
        state: &client::State,
        installed: &[model::InstalledGame],
        copies: &[model::InstalledGame],
    ) -> Self {
        // An unavailable review recheck is read-only. Keep a byte-equivalent
        // draft (with a fresh input fence) or retire it to the updated list;
        // never rebind/auto-apply a replacement registration.
        let draft = catalog::unchanged_review(job.request.review.as_ref(), snapshot.review);
        let changed = job.changed || (job.request.review.is_some() && draft.is_none());
        let mut picker = Self {
            visit,
            first_frame: frame,
            seen_frame: frame,
            review_opened: frame,
            opener: job.opener,
            review_scroll: 0.0,
            saved: snapshot.saved,
            catalog: snapshot.catalog,
            automatic_check: snapshot.automatic_check,
            default_check: snapshot.default_check,
            draft,
            changed,
            save_failed: false,
            device_error: false,
            aux_return: None,
            dependency_visit: Id::new("runtime-dependencies-unset"),
            draft_dependency: None,
        };
        picker.dependency_visit = picker_dependencies(&picker, state, installed, copies);
        if let Some(draft) = &picker.draft {
            let (work, stamp) = runtime_work(draft, state, installed, copies);
            if work.active() {
                picker.draft = None;
                picker.changed = true;
            } else {
                picker.draft_dependency = Some(stamp);
            }
        }
        picker
    }

    fn shown_check(&self, kind: ShownCheck) -> Option<&Check> {
        match kind {
            ShownCheck::Automatic => Some(&self.automatic_check),
            ShownCheck::Default => self.default_check.as_ref(),
            ShownCheck::Catalog(idx) => self.catalog.get(idx).map(|r| &r.check),
        }
    }
}

impl PickerListView {
    fn build(
        picker: &Picker,
        native: Option<(bool, bool)>,
        default: Option<&str>,
        builds: &[(String, String)],
        visit: Id,
        state: &client::State,
        installed: &[model::InstalledGame],
        copies: &[model::InstalledGame],
    ) -> Self {
        let refresh_id = visit.with("refresh");
        let (saved_work, _) = runtime_work(&picker.saved, state, installed, copies);
        let warning = missing_compat_tool_warning(&picker.saved).filter(|_| !saved_work.active());
        let reset_id = warning.as_ref().map(|_| visit.with("reset-to-automatic"));
        let mut preferred = reset_id;
        let summary = format!(
            "{} · {}",
            runtime_row_status(None, saved_work, true),
            description(&picker.saved),
        );
        let dependency_notice = dependency_notice(picker.saved.issue, state.link);
        let choices = if picker.saved.source.is_some() {
            compatibility_choices(native, default, builds)
        } else {
            preferred = Some(refresh_id);
            Vec::new()
        };
        let mut rows = Vec::with_capacity(choices.len());
        for (choice, label) in choices {
            let selected = picker.saved.matches(choice);
            let shown_kind = if choice.is_none() {
                Some(ShownCheck::Automatic)
            } else if choice == Some(client::DEFAULT_PROTON) {
                picker.default_check.as_ref().map(|_| ShownCheck::Default)
            } else {
                picker
                    .catalog
                    .iter()
                    .position(|r| r.check.choice.as_deref() == choice)
                    .map(ShownCheck::Catalog)
            };
            let shown = shown_kind.and_then(|kind| picker.shown_check(kind));
            let item = catalog_focus_id(visit, choice, shown.and_then(|r| r.witness.as_ref()));
            if picker.saved.prefer_choice(choice) {
                preferred = Some(item);
            }
            // Automatic remains a preference, not an installed-version row.
            // Bind its resolver witness for input without changing its badge.
            let status_check = shown
                .filter(|_| choice.is_some())
                .or_else(|| selected.then_some(&picker.saved));
            let work = status_check.map_or(RuntimeWork::Idle, |check| {
                runtime_work(check, state, installed, copies).0
            });
            let unavailable = status_check.is_some_and(|r| r.issue.is_some());
            let status = runtime_row_status(status_check, work, selected);
            rows.push(PickerRowView {
                choice: choice.map(String::from),
                label,
                item,
                selected,
                shown: shown_kind,
                work,
                unavailable,
                status,
            });
        }
        Self {
            warning,
            reset_id,
            summary,
            dependency_notice,
            rows,
            preferred,
            refresh_id,
        }
    }
}

fn source_still_current(painted: Option<&Source>, fresh: Option<&Source>) -> bool {
    fresh.is_some() && painted == fresh
}

fn selection_still_shown(shown: Option<&Check>, fresh: &Check, same_source: bool) -> bool {
    // Only Native Linux needs no catalog projection. Never treat the absence
    // of a painted runtime choice as consent to the latest discovery result.
    same_source && match shown {
        Some(shown) => shown == fresh,
        None => fresh.choice.as_deref() == Some(client::NATIVE) && fresh.linux,
    }
}

fn device_preset_item(visit: Id, selected: DeviceEmulationPreset, option: DeviceEmulationPreset) -> Id {
    visit.with(("device-emulation", selected, option))
}

fn save_painted_preset(
    same_source: bool, shown: &DeviceEmulationPolicy, preset: DeviceEmulationPreset,
    save: impl FnOnce(&DeviceEmulationPolicy, DevicePreferenceChange) -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    if !same_source {
        return Err(ErrorKind::WouldBlock.into());
    }
    if shown.preset == preset {
        return Ok(false);
    }
    save(shown, DevicePreferenceChange::Preset(preset))
}

fn picker_continues(previous: Id, current: Id, seen: u64, frame: u64) -> bool {
    previous == current && (seen..=seen.saturating_add(1)).contains(&frame)
}

fn picker_input_ready(pass: usize, first_frame: u64, frame: u64, returning: bool) -> bool {
    pass == 0 && frame > first_frame && !returning
}

fn review_body_scroll(offset: f32, content_height: f32, body_height: f32, delta: f32) -> f32 {
    let extent = (content_height - body_height).max(0.0);
    let delta = if delta.is_finite() { delta } else { 0.0 };
    (offset + delta).clamp(0.0, extent)
}

fn restore_picker_focus(bp: &mut BigPicture, ui: &Ui, row: Id) {
    let _ = bp.focus.take_press();
    bp.focus.redirect_direction(row);
    bp.preferred = Some(row);
    ui.ctx().request_repaint();
}

fn review_return_row(opener: Id, refresh: Id, registered: impl Fn(Id) -> bool) -> Option<Id> {
    if registered(opener) {
        Some(opener)
    } else {
        registered(refresh).then_some(refresh)
    }
}

// Geometry only. A witness-specific row ID and the picker visit scope
// the anchor; neither an unchanged name nor this receipt authorizes Apply.
#[derive(Clone, Copy)]
struct ReviewOrigin {
    visit: Id,
    row: Id,
    fraction: f32,
}

impl ReviewOrigin {
    fn capture(visit: Id, row: Id, rect: Rect, clip: Rect) -> Option<Self> {
        if !rect.is_finite() || !rect.is_positive() || !clip.is_finite() || !clip.contains_rect(rect) {
            return None;
        }
        let travel = (clip.height() - rect.height()).max(0.0);
        let fraction = if travel > 0.0 { ((rect.top() - clip.top()) / travel).clamp(0.0, 1.0) } else { 0.0 };
        Some(Self { visit, row, fraction })
    }

    fn target(self, visit: Id, row: Id, rect: Rect, clip: Rect, painted_offset: f32) -> Option<f32> {
        if self.visit != visit || self.row != row || !rect.is_finite() || !rect.is_positive()
            || !clip.is_finite() || !clip.is_positive() || rect.height() > clip.height()
            || rect.left() < clip.left() || rect.right() > clip.right() || !painted_offset.is_finite()
        {
            return None;
        }
        let top = clip.top() + self.fraction * (clip.height() - rect.height());
        let offset = painted_offset + rect.top() - top;
        offset.is_finite().then_some(offset.max(0.0))
    }
}

fn take_review_origin(ui: &Ui, key: Id) -> Option<ReviewOrigin> {
    ui.ctx().data_mut(|d| {
        let origin = d.get_temp::<ReviewOrigin>(key);
        d.remove::<ReviewOrigin>(key);
        origin
    })
}

fn restore_review_origin(
    bp: &mut BigPicture, ui: &Ui, visit: Id, opener: Id, refresh: Id, origin_key: Id, clip: Rect,
) {
    let origin = take_review_origin(ui, origin_key);
    let Some(row) = review_return_row(opener, refresh, |row| bp.focus.exists(row)) else { return; };
    restore_picker_focus(bp, ui, row);
    if let Some(origin) = origin
        && let Some((rect, Place::Page)) = bp.focus.focused()
        && let Some(target) = origin.target(visit, row, rect, clip, bp.scroller("page").pos)
    {
        // Restore the content coordinate from actual registration. Do not
        // also apply the host's generic focus-follow margin this frame.
        bp.scroller("page").target = target;
        bp.focus.moved = false;
    }
}

fn picker_controls_visible(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && !ui.is_sizing_pass() && !ui.ctx().will_discard()
        && ui.ctx().current_pass_index() == 0 && !bp.launch_dialog
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.osk_open() && super::super::handoff::focused(ui.ctx())
}

// The suspended list must not receive the review's wheel/stick intent
// after this page yields back to the host. Returns can use the same fence.
fn take_review_scroll(ui: &Ui, f: &mut Frame) -> (f32, f32) {
    (
        std::mem::take(&mut f.stick_scroll),
        ui.ctx().input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y)),
    )
}

#[derive(Clone, Copy)]
struct ReviewLayout {
    card: Rect,
    body: Rect,
    cancel: Rect,
    secondary: Option<Rect>,
}

fn review_layout(view: Rect, s: f32, wanted: [f32; 2], text_h: f32, has_secondary: bool) -> ReviewLayout {
    use crate::bigpicture::steam_ui::modals::{confirm_card_width, zoo};

    let inset = (16.0 * s).min(view.width().min(view.height()) * 0.04);
    let room = view.shrink(inset);
    let width = confirm_card_width(room, s).max(320.0 * s).min(room.width());
    let pad = (24.0 * s).min(width * 0.08).min(room.height() * 0.08);
    let inner_w = width - 2.0 * pad;
    let gap = (12.0 * s).min(inner_w * 0.08).min(room.height() * 0.05);
    // The horizontal pair has equal widths. Sum alone is insufficient
    // when either translation is much longer than the other.
    let stack = has_secondary && 2.0 * wanted[0].max(wanted[1]) + gap > inner_w;
    let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX)
        .min(room.height() * 0.33);
    let actions_h = if stack { 2.0 * btn_h + gap } else { btn_h };
    let height = (2.0 * pad + text_h + gap + actions_h).min(room.height());
    let card = Rect::from_center_size(room.center(), vec2(width, height));
    let content = card.shrink(pad);
    let action_top = content.bottom() - actions_h;
    let body = Rect::from_min_max(
        content.min, pos2(content.right(), (action_top - gap).max(content.top())),
    );
    let button = |x, y, w| Rect::from_min_size(pos2(x, y), vec2(w, btn_h));
    let (cancel, secondary) = if !has_secondary {
        (button(content.left(), action_top, inner_w), None)
    } else if stack {
        (
            button(content.left(), action_top, inner_w),
            Some(button(content.left(), action_top + btn_h + gap, inner_w)),
        )
    } else {
        let w = (inner_w - gap) * 0.5;
        (
            button(content.left(), action_top, w),
            Some(button(content.right() - w, action_top, w)),
        )
    };
    ReviewLayout { card, body, cancel, secondary }
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(96).collect()
}

fn pinned_label(raw: &str) -> Option<String> {
    // Reuse the launcher's identifier contract; do not print a saved path or bidi override.
    let diagnostic = client::format_missing_compat_tool(raw);
    client::missing_compat_tool_name(&diagnostic).map(clean)
}

fn description(check: &Check) -> String {
    let name = match check.choice.as_deref() {
        None => t!("Automatic").to_string(),
        Some(client::NATIVE) => t!("Native (Linux)").to_string(),
        Some(client::DEFAULT_PROTON) => t!("Default Proton").to_string(),
        Some(name) => safe_tool_label(name).unwrap_or_else(||
            t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.").to_owned()),
    };
    let label = if check.linux {
        t!("Linux games built for x86 may need FEX and guest libraries.").to_string()
    } else if let Some(tool) = &check.tool {
        let mut label=catalog_label(tool,check.witness.as_ref().is_some_and(|w|w.arm64));
        if let Some(key)=safe_tool_label(&tool.name) && key!=name && key!=label {
            label.push_str(&format!(" ({key})"));
        }
        label
    } else {
        String::new()
    };
    let mut line = if label.is_empty() || label == name { name } else { format!("{name} · {label}") };
    if let Some(issue) = check.issue {
        line.push_str(" — ");
        line.push_str(issue_text(issue));
    }
    line
}

fn missing_compat_tool_warning(saved: &Check) -> Option<String> {
    if !saved.can_reset_pin() {
        return None;
    }
    let name = match saved.choice.as_deref() {
        Some(client::DEFAULT_PROTON) | None => t!("Default Proton").to_string(),
        Some(client::NATIVE) => t!("Native (Linux)").to_string(),
        Some(raw) => match pinned_label(raw) {
            Some(name) => name,
            None => return Some(t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.").into()),
        },
    };
    Some(t!(
        "Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.",
        name = name
    ))
}

fn reset_to_automatic_with(saved: &mut Check, clear: impl FnOnce() -> bool) -> bool {
    if !clear() {
        return false;
    }
    saved.choice = None;
    saved.issue = None;
    true
}

fn paint_missing_tool_banner(ui: &Ui, f: &Frame, y: &mut f32, msg: &str) {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(950.0 * s);
    if f.is_steam_skin() {
        let measured = paint::wrapped(
            ui.painter(),
            pos2(left + 44.0 * s, *y + 12.0 * s),
            msg,
            w::font(15.0 * s),
            Color32::TRANSPARENT,
            (width - 56.0 * s).max(120.0 * s),
            3,
        );
        let banner_h = (measured.height() + 24.0 * s).max(52.0 * s);
        let rect = Rect::from_min_size(pos2(left, *y), vec2(width, banner_h));
        crate::bigpicture::steam_ui::primitives::sp_warning_callout(ui.painter(), rect, msg, false, s);
        *y = rect.bottom() + 12.0 * s;
        return;
    }
    let pad_x = 16.0 * s;
    let pad_y = 12.0 * s;
    let amber = Color32::from_rgb(0xe8, 0xa2, 0x38);
    let bg = Color32::from_rgb(0x28, 0x23, 0x1b);
    let text_color = amber;
    let text_left = left + pad_x + 8.0 * s;
    let text_w = (width - 2.0 * pad_x - 8.0 * s).max(120.0 * s);
    let measured = paint::wrapped(
        ui.painter(),
        pos2(text_left, *y + pad_y),
        msg,
        w::font_semibold(18.0 * s),
        Color32::TRANSPARENT,
        text_w,
        4,
    );
    let banner_h = (measured.height() + 2.0 * pad_y).max(52.0 * s);
    let rect = Rect::from_min_size(pos2(left, *y), vec2(width, banner_h));
    let r = paint::radius(8.0 * s);
    ui.painter().rect_filled(rect, r, bg);
    ui.painter()
        .rect_stroke(rect, r, Stroke::new(1.5, amber), StrokeKind::Inside);
    let strip = Rect::from_min_size(rect.min, vec2(4.0 * s, rect.height()));
    ui.painter().rect_filled(strip, paint::radius(2.0), amber);
    let _ = paint::wrapped(
        ui.painter(),
        pos2(text_left, rect.top() + pad_y),
        msg,
        w::font_semibold(18.0 * s),
        text_color,
        text_w,
        4,
    );
    *y = rect.bottom() + 12.0 * s;
}

fn section_heading(ui: &Ui, f: &Frame, y: &mut f32, text: &str, major: bool) {
    if f.is_steam_skin() {
        let left = f.view.left() + f.pad;
        let width = (f.view.width() - 2.0 * f.pad).min(950.0 * f.s);
        crate::bigpicture::steam_ui::modals::zoo::paint_zoo_section_heading(
            ui.painter(), left, y, width, text, major, f.s,
        );
    } else {
        heading(ui, f, y, text);
    }
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, text: &str) {
    let left = f.view.left() + f.pad;
    let color = if f.is_steam_skin() {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    *y = paint::wrapped(ui.painter(), pos2(left, *y), text, w::font(20.0 * f.s), color, f.view.width() - 2.0 * f.pad, usize::MAX)
        .bottom()
        + 16.0 * f.s;
}

fn steam_row_colors(focused: bool, is_selected: bool) -> (Color32, Color32, Color32, Color32, Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::BLUE_8,
            SpPalette::GREYNEUTRAL_8,
            if is_selected { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_11 },
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

struct RuntimeRowText {
    normal: std::sync::Arc<egui::Galley>,
    emphasized: std::sync::Arc<egui::Galley>,
    status: Option<std::sync::Arc<egui::Galley>>,
    stack_status: bool,
    label_height: f32,
    block_height: f32,
    height: f32,
}

fn runtime_row_text(p: &egui::Painter, width: f32, s: f32, label: &str, status: &str) -> RuntimeRowText {
    let wrap = |text: &str, font: egui::FontId, width: f32| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    let inline_status = (!status.is_empty()).then(|| wrap(status, w::font_semibold(15.0 * s), width * 0.35));
    let status_w = inline_status.as_ref().map_or(0.0, |g| g.size().x + 24.0 * s);
    let full_label_w = width - 62.0 * s;
    let stack_status = inline_status.is_some() && full_label_w - status_w < 180.0 * s;
    let status = if stack_status {
        Some(wrap(status, w::font_semibold(15.0 * s), full_label_w))
    } else {
        inline_status
    };
    let label_w = if stack_status { full_label_w } else { full_label_w - status_w };
    let normal = wrap(label, w::font(17.0 * s), label_w);
    let emphasized = wrap(label, w::font_semibold(17.0 * s), label_w);
    // Measure both weight variants before registering the hit box. Focus
    // changes must not move this row or the exact selection below it.
    let label_height = normal.size().y.max(emphasized.size().y);
    let status_height = status.as_ref().map_or(0.0, |g| g.size().y);
    let block_height = if stack_status { label_height + 6.0 * s + status_height }
        else { label_height.max(status_height) };
    let height = (54.0 * s).max(44.0).max(block_height + 16.0 * s);
    RuntimeRowText { normal, emphasized, status, stack_status, label_height, block_height, height }
}

fn row(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32, key: Id, icon: &str, label: &str, status: &str, ready: bool) -> bool {
    row_with_selection(bp, ui, f, y, key, icon, label, status,
        !status.is_empty() && status != t!("Unavailable"), ready)
}

fn row_with_selection(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32, key: Id,
    icon: &str, label: &str, status: &str, is_selected: bool, ready: bool) -> bool
{
    let width = (f.view.width() - 2.0 * f.pad).min(950.0 * f.s);
    let text = f.is_steam_skin().then(|| runtime_row_text(ui.painter(), width, f.s, label, status));
    let h = text.as_ref().map_or((54.0 * f.s).max(44.0), |text| text.height);
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, h));
    *y += h + (8.0 * f.s).max(6.0);
    let clip = ui.clip_rect().intersect(f.view);
    let hit = if let Some(text) = text {
        use crate::bigpicture::steam_ui::modals::zoo;
        let hit = bp.focus.item(ui, key, rect, clip, Place::Page);
        suppress_outer_ring_if_steam(bp, true, hit.focused);
        let p = ui.painter();
        let r = zoo::scale_radius(zoo::CARD_RADIUS_CSS, f.s);
        let (fill, ink, sub_ink, border, icon_color) = steam_row_colors(hit.focused, is_selected);
        if hit.focused {
            zoo::paint_button_focus_shadow(p, rect, f.s);
        }
        p.rect_filled(rect, r, fill);
        p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
        if is_selected && !hit.focused {
            let accent = Rect::from_min_size(
                pos2(rect.left(), rect.top() + 4.0 * f.s),
                vec2((3.0 * f.s).max(2.0), (rect.height() - 8.0 * f.s).max(4.0)),
            );
            p.rect_filled(accent, egui::CornerRadius::ZERO, SpPalette::BLUE_8);
        }
        let cy = rect.center().y;
        let icon_x = rect.left() + 18.0 * f.s;
        p.text(pos2(icon_x, cy), Align2::LEFT_CENTER, icon, w::font(18.0 * f.s), icon_color);
        let text_painter = p.with_clip_rect(rect.intersect(clip));
        let text_left = icon_x + 28.0 * f.s;
        let top = cy - text.block_height * 0.5;
        if let Some(galley) = text.status {
            let (pos, align) = if text.stack_status {
                (pos2(text_left, top + text.label_height + 6.0 * f.s), Align2::LEFT_TOP)
            } else {
                (pos2(rect.right() - 16.0 * f.s, cy), Align2::RIGHT_CENTER)
            };
            paint::line_galley(&text_painter, pos, align, status, galley, sub_ink);
        }
        let (pos, align) = if text.stack_status {
            (pos2(text_left, top), Align2::LEFT_TOP)
        } else {
            (pos2(text_left, cy), Align2::LEFT_CENTER)
        };
        paint::line_galley(
            &text_painter, pos, align, label,
            if hit.focused || is_selected { text.emphasized } else { text.normal }, ink,
        );
        hit
    } else {
        compact_row(bp, ui, f, key, rect, icon, label, status)
    };
    // A partial row is still registered so the host can reveal it before
    // another A, but cannot start a review or edit a preference.
    hit.activated
        && ready
        && hit.response.is_some()
        && rect.is_positive()
        && clip.contains_rect(rect)
        && ui.is_enabled()
        && !bp.focus.moved
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && !bp.osk_open()
        && super::super::handoff::focused(ui.ctx())
}

#[derive(Clone, Debug, PartialEq)]
struct Source {
    volume: LibraryId,
    native: Option<(bool, bool)>,
}

fn pending_operation(state: &client::State, id: AppId) -> bool {
    // A queued/held request or a dequeued worker can own the app before a
    // progress snapshot exists (or while the previous result is still shown).
    super::super::manage::local_storage_worker_active(state, id)
        || state.download_queue.contains(&id)
        || state.download_held(id)
        || crate::builtin::downloads::held_ui::worker_active(state, id)
        || state
            .downloads
            .get(&id)
            .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
}

// Download/operation ownership is by the actual registered tool/runtime AppId,
// not its display name or the game whose properties happen to be open.
// Copy metadata is included in the witness so Done/replacement can't revive
// an old confirmation merely because the tool key stayed the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum RuntimeWork {
    Idle,
    UpdateRequired,
    Queued,
    Busy,
    Downloading,
}
impl RuntimeWork {
    fn active(self) -> bool { matches!(self, Self::Queued | Self::Busy | Self::Downloading) }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::UpdateRequired => Some(t!("Update required")),
            Self::Queued => Some(t!("Queued")),
            Self::Busy => Some(t!("Busy")),
            Self::Downloading => Some(t!("Downloading")),
        }
    }
}

fn runtime_work(
    check: &Check, state: &client::State, installed: &[model::InstalledGame],
    copies: &[model::InstalledGame],
) -> (RuntimeWork, Id) {
    let mut status = RuntimeWork::Idle;
    let mut stamp = Id::new(("runtime-dependency", check.choice.as_deref(), check.witness.as_ref()));
    if let Some(tool) = &check.tool {
        let deps = [(tool.app_id, Some(tool.dir.as_path())),
            (tool.runtime_app, check.runtime.as_deref().and_then(Path::parent))];
        for (app, dir) in deps {
            let Some(app) = app.filter(|&id| id != 0) else { continue };
            let mut work = RuntimeWork::Idle;
            if pending_operation(state, app) {
                work = match state.downloads.get(&app).map(|d| d.phase) {
                    Some(model::DownloadPhase::Downloading) => RuntimeWork::Downloading,
                    Some(model::DownloadPhase::Queued) => RuntimeWork::Queued,
                    _ if state.download_queue.contains(&app) || state.download_held(app) => RuntimeWork::Queued,
                    _ => RuntimeWork::Busy,
                };
            }
            if state.restoring.as_ref().is_some_and(|job| job.app_id == app) {
                work = work.max(RuntimeWork::Busy);
            }
            for copy in installed.iter().chain(copies).filter(|copy|
                copy.app_id == app && dir.is_some_and(|dir| copy.install_dir == dir))
            {
                work = work.max(match copy.state {
                    model::InstallState::Downloading => RuntimeWork::Downloading,
                    model::InstallState::UpdateRequired => RuntimeWork::UpdateRequired,
                    _ => RuntimeWork::Idle,
                });
                // Progress byte counters are not a new choice/visit. Only
                // include completed copy metadata when there is no active work.
                let completed = (!work.active()).then_some((
                    copy.last_updated, copy.last_update_bytes, copy.size_on_disk));
                stamp = stamp.with((app, &copy.install_dir, &copy.library, copy.state.label(), completed));
            }
            status = status.max(work);
            stamp = stamp.with((app, work));
        }
    }
    (status, stamp)
}

fn review_dependency_current(expected: Option<Id>, activity: (RuntimeWork, Id)) -> bool {
    !activity.0.active() && expected == Some(activity.1)
}

fn apply_dependency_review(
    draft: &Check, fresh: &Check, saved: &Option<String>, current: &Option<String>,
    expected: Option<Id>, activity: (RuntimeWork, Id), save: impl FnOnce() -> bool,
) -> ApplyReview {
    if !review_dependency_current(expected, activity) {
        ApplyReview::Changed
    } else {
        review_secondary(draft, fresh, saved, current, save)
    }
}

fn picker_dependencies(
    picker: &Picker, state: &client::State, installed: &[model::InstalledGame],
    copies: &[model::InstalledGame],
) -> Id {
    let mut stamp = Id::new("picker-dependencies");
    for check in std::iter::once(&picker.saved).chain(picker.default_check.iter())
        .chain(picker.catalog.iter().map(|row| &row.check))
    {
        stamp = stamp.with(runtime_work(check, state, installed, copies).1);
    }
    stamp
}

fn runtime_row_status(check: Option<&Check>, work: RuntimeWork, selected: bool) -> String {
    let detail = work.label().or_else(|| check.and_then(|check| match check.issue {
        Some(Issue::Architecture | Issue::AmbiguousTool) => check.issue.map(issue_text),
        Some(_) => Some(t!("Unavailable")),
        None if !selected => Some(t!("Installed")),
        None => None,
    }));
    match (selected, detail) {
        (true, Some(detail)) => format!("{} · {detail}", t!("Selected")),
        (true, None) => t!("Selected").to_owned(),
        (false, Some(detail)) => detail.to_owned(),
        (false, None) => String::new(),
    }
}

fn operation_block(state: &client::State, id: AppId) -> Option<Issue> {
    if state.playing == Some(id) || state.launching == Some(id) {
        Some(Issue::Busy)
    } else if pending_operation(state, id) || state.restoring.as_ref().is_some_and(|job| job.app_id == id) {
        Some(Issue::Storage)
    } else {
        None
    }
}

// Keep the selection tied to the observed copy/build, even if an update
// finished between paints and reused the same install directory.
fn installation_visit(
    visit: Id, installed: Option<&model::InstalledGame>, id: AppId, dir: &Path,
) -> Id {
    let copy = installed.filter(|game| game.app_id == id && game.install_dir == dir).map(|game|
        (&game.library, game.state.label(), game.last_updated, game.last_update_bytes, game.size_on_disk));
    visit.with(copy)
}

// Keep the exact existing selected-copy/mount authority on the UI boundary;
// only owned metadata leaves it. The slower build/executable and catalog
// reads can now run on the native runtime without borrowing the application.
#[derive(Clone)]
struct SourceSeed {
    volume: LibraryId,
    app: model::OwnedApp,
    dir: PathBuf,
}

impl SourceSeed {
    fn same(&self, other: &Self) -> bool {
        self.volume == other.volume && self.dir == other.dir
            && self.app.app_id == other.app.app_id && self.app.kind == other.app.kind
            && self.app.launch.len() == other.app.launch.len()
            && self.app.launch.iter().zip(&other.app.launch).all(|(a,b)|
                a.executable == b.executable && a.arguments == b.arguments
                && a.working_dir == b.working_dir && a.description == b.description
                && a.os_list == b.os_list && a.beta_key == b.beta_key)
    }

    fn read(&self) -> Result<Source, Issue> {
        // A missing Linux build alone cannot establish that Windows files exist.
        let native = client::compatibility_build(&self.app, &self.dir)
            .map_err(|_| Issue::Library)?;
        Ok(Source { volume: self.volume.clone(), native })
    }

    fn mount_current(&self) -> bool {
        self.volume.check_launch(&self.dir).is_ok()
    }
}

fn source_seed(bp: &BigPicture, f: &Frame, id: AppId, dir: &Path) -> Result<SourceSeed, Issue> {
    let state = &f.app.state;
    if let Some(issue) = operation_block(state, id) {
        return Err(issue);
    }
    let app = state.apps.as_ref().and_then(|apps| apps.get(&id))
        .filter(|app| app.app_id == id && !app.is_dlc()).ok_or(Issue::Platform)?;
    let game = bp.installation(f.app, id)
        .filter(|g| g.app_id == id && g.install_dir == dir
            && matches!(g.state, model::InstallState::Installed | model::InstallState::UpdateRequired))
        .ok_or(Issue::Library)?;
    let volume = match bp.slot.volume_for_action(f.app, id, super::MainAction::Play).map_err(|_| Issue::Storage)? {
        Some(volume) => volume,
        None => {
            let volume = match odin_storage::scanned_library(&game.library) {
                Ok(volume) => volume,
                Err(StorageError::ReadOnly | StorageError::PermissionDenied | StorageError::SpaceUnknown) => {
                    LibraryId::for_launch(&game.library).map_err(storage_issue)?
                }
                Err(error) => return Err(storage_issue(error)),
            };
            volume.check_launch(dir).map_err(storage_issue)?;
            volume
        }
    };
    Ok(SourceSeed { volume, app: app.clone(), dir: dir.to_owned() })
}

// Explicit row selection, Apply and stale-pin reset always perform the
// original live source and registration checks, never trust the worker cache.
fn source(bp: &BigPicture, f: &Frame, id: AppId, dir: &Path) -> Result<Source, Issue> {
    source_seed(bp, f, id, dir)?.read()
}

// No mutable application preference is touched until a separate Apply.
// Reopening the page, switching copies or changing the saved choice drops
// any pending edit. A different tool under the old name also needs review.
pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, dir: &Path, y: &mut f32) -> bool {
    let key = Id::unique(("bp-runtime-picker", ui.ctx().viewport_id()));
    let catalog_key = key.with("read-catalog");
    let origin_key = key.with("review-origin");
    let clip = ui.clip_rect().intersect(f.view);
    let return_visible = clip.is_positive() && picker_controls_visible(bp, ui);
    catalog::observe_page(ui.ctx(), catalog_key, key, origin_key);
    let frame = ui.ctx().cumulative_frame_nr();
    if id == 0 || f.app.state.steam_id == 0 || f.app.state.launch_epoch == 0
        || f.app.state.phase != client::state::Phase::LoggedIn
        || f.app.demo || f.app.exiting || f.app.state.account == "demo"
    {
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        ui.ctx().data_mut(|d| {
            d.remove::<Picker>(key);
            d.remove::<catalog::Job>(catalog_key);
            d.remove::<ReviewOrigin>(origin_key);
        });
        note(ui, f, y, t!("The saved compatibility choice is unavailable for this installation."));
        return false;
    }
    let has_app = f.app.state.apps.as_ref().is_some_and(|apps| apps.get(&id).is_some_and(|app| app.app_id == id && !app.is_dlc()));
    if let Some(issue) = operation_block(&f.app.state, id) {
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        ui.ctx().data_mut(|d| {
            d.remove::<Picker>(key);
            d.remove::<catalog::Job>(catalog_key);
            d.remove::<ReviewOrigin>(origin_key);
        });
        bp.focus.take_press();
        note(ui, f, y, issue_text(issue));
        return false;
    }
    let current = client::app_proton(id);
    let global = client::proton_override();
    let visit = installation_visit(
        key.with((
            f.app.state.steam_id, f.app.state.launch_epoch, id, dir, bp.page_focus_epoch,
            bp.page_since.to_bits(), has_app, global.as_deref(), current.as_deref(),
        )),
        bp.installation(f.app, id), id, dir,
    );
    let prior = ui.ctx().data(|d| d.get_temp::<Picker>(key))
        .filter(|p| picker_continues(p.visit, visit, p.seen_frame, frame));
    let opener = prior.as_ref().and_then(|p| p.opener);
    let dependencies_changed = prior.as_ref().is_some_and(|p| {
        let state = &f.app.state;
        let installed = &f.app.local.games;
        let copies = &f.app.local.installations;
        p.dependency_visit != picker_dependencies(p, state, installed, copies)
            || p.draft.as_ref().is_some_and(|draft| {
                !review_dependency_current(p.draft_dependency, runtime_work(draft, state, installed, copies))
            })
    });
    let changed = prior.as_ref().is_some_and(|picker|
        (picker.changed && picker.draft.is_none()) || (dependencies_changed && picker.draft.is_some()));
    if dependencies_changed {
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        // Drop the old picker once, so the new bounded job isn't discarded
        // again on each waiting frame. Its exact opener is retained below.
        ui.ctx().data_mut(|d| {
            d.remove::<Picker>(key);
            d.remove::<catalog::Job>(catalog_key);
        });
    }
    let mut picker = if let Some(picker) = prior
        .filter(|p| !dependencies_changed && p.saved.choice == current && bp.compat_cache.as_ref().is_some_and(|c| c.0 == id))
    {
        picker
    } else {
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        let may_start = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
        let previous_job = ui.ctx().data(|d| d.get_temp::<catalog::Job>(catalog_key))
            .filter(|p| p.continues(visit, frame));
        let mut job = match previous_job {
            Some(job) => job,
            None if may_start => {
                if opener.is_none() { take_review_origin(ui, origin_key); }
                // Snapshot the existing live copy witness once, never issue a
                // registry/compat-tools/script scan from a UI paint.
                let request = catalog::Request::new(
                    id, current.clone(), global.clone(),
                    source_seed(bp, f, id, dir), None,
                );
                catalog::Job::new(visit, frame, opener, changed, request)
            }
            None => {
                ui.ctx().data_mut(|d| d.remove::<catalog::Job>(catalog_key));
                note(ui, f, y, t!("Loading…"));
                ui.ctx().request_repaint();
                return false;
            }
        };
        job.seen_frame = frame;
        let snapshot = job.poll(&f.app._rt, ui.ctx(), frame, may_start);
        let snapshot = snapshot.and_then(|snapshot| {
            // The receipt is only admitted on an active matching visit, the
            // exact live owner's mount/build metadata and preference, and an
            // unchanged single-revision catalog root/directory observation.
            let fresh = source_seed(bp, f, id, dir);
            let live_pin = client::app_proton(id);
            let live_global = client::proton_override();
            job.admit_snapshot(snapshot, frame, &current, &global, &live_pin, &live_global, &fresh)
        });
        let Some(snapshot) = snapshot else {
            if let Some((issue, failed_frame)) = job.failure() {
                note(ui, f, y, issue_text(issue));
                let refresh_id = visit.with("refresh");
                bp.preferred = Some(refresh_id);
                let returning = job.opener.is_some();
                if returning && return_visible {
                    let _ = bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                    let _ = take_review_scroll(ui, f);
                }
                let ready = may_start && frame > failed_frame && !returning;
                if row(bp, ui, f, y, refresh_id, icons::REFRESH, t!("Refresh"), "", ready) {
                    // Explicit retry; a later frame owns a fresh request.
                    ui.ctx().data_mut(|d| {
                        d.remove::<catalog::Job>(catalog_key);
                    });
                    ui.ctx().request_repaint();
                    return false;
                }
                if return_visible && let Some(opener) = job.opener.take() {
                    // The failed catalog has only its real Retry row. Never
                    // leave focus on the retired review's Refresh/Cancel ID.
                    restore_review_origin(bp, ui, visit, opener, refresh_id, origin_key, clip);
                }
            } else {
                // No applyable or stale rows while waiting. B remains owned
                // by the enclosing Properties page, not this read worker.
                let _ = bp.focus.take_press();
                note(ui, f, y, t!("Loading…"));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.ctx().data_mut(|d| d.insert_temp(catalog_key, job));
            return false;
        };
        ui.ctx().data_mut(|d| d.remove::<catalog::Job>(catalog_key));
        bp.compat_cache = Some((id, snapshot.native, snapshot.default.clone(), snapshot.builds.clone()));
        Picker::from_snapshot(
            visit,
            frame,
            &job,
            snapshot,
            &f.app.state,
            &f.app.local.games,
            &f.app.local.installations,
        )
    };

    let mut refresh = false;
    let editing = picker.draft.is_some();
    let returning = !editing && picker.opener.is_some();
    let return_to = if returning && return_visible { picker.opener.take() } else { None };
    if return_to.is_some() {
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        let _ = take_review_scroll(ui, f);
    }
    let aux_return = picker.aux_return.take();
    let input_ready = !ui.ctx().will_discard() && picker_input_ready(
        ui.ctx().current_pass_index(), picker.first_frame, frame, returning || aux_return.is_some(),
    );
    if let Some(draft) = &picker.draft {
        let cancel = visit.with("cancel");
        let can_apply = draft.can_apply();
        // Distinct IDs prevent a queued recheck click from applying the
        // preference after the repaired tool becomes available.
        let secondary = visit.with(if can_apply { "apply" } else { "review-refresh" });
        if bp.focus.current != Some(cancel) && bp.focus.current != Some(secondary) {
            let _ = bp.focus.take_press();
            bp.focus.redirect_direction(cancel);
        }
        bp.preferred = Some(cancel);
        let ready = input_ready && frame > picker.review_opened;
        let save_error = t!("Launch options could not be saved; try again.");
        let cancel_activated;
        let mut secondary_activated = false;
        if f.is_steam_skin() {
            use crate::bigpicture::steam_ui::modals::zoo;
            let s = f.s;
            let view = clip;
            // Don't take input away from a higher layer while covered.
            let (stick_scroll, wheel_scroll) = if return_visible {
                take_review_scroll(ui, f)
            } else {
                (0.0, 0.0)
            };
            if !view.is_positive() {
                bp.compat_cache = None;
                bp.odin_display_cache = None;
                ui.ctx().data_mut(|d| d.remove::<Picker>(key));
                return false;
            }
            let labels = [t!("Cancel"), if can_apply { t!("Apply") } else { t!("Refresh") }];
            let wanted = labels.map(|label| paint::pill_width(ui, true, label, s));
            let measure = review_layout(view, s, wanted, 0.0, true).body.width();
            let mut lines = vec![(
                t!("Review launch preference").to_owned(), w::font_bold(24.0 * s),
                SpPalette::HIGH_EMPHASIS,
            )];
            if picker.save_failed {
                lines.push((save_error.to_owned(), w::font(17.0 * s), SpPalette::AMBER));
            }
            lines.push((description(draft), w::font(17.0 * s), SpPalette::HIGH_EMPHASIS));
            if let Some(text) = dependency_notice(draft.issue, f.app.state.link) {
                lines.push((text.to_owned(), w::font(17.0 * s), SpPalette::AMBER));
            }
            if can_apply {
                lines.push((
                    t!("Apply saves this choice for this game. Cancel keeps the previous setting.").to_owned(),
                    w::font(17.0 * s), SpPalette::GREYNEUTRAL_12,
                ));
            }
            let rows: Vec<_> = lines.into_iter().map(|(text, font, ink)| {
                let mut job = egui::text::LayoutJob::simple(text, font, ink, measure.max(1.0));
                job.wrap.break_anywhere = true;
                (ui.painter().layout_job(job), ink)
            }).collect();
            let gap = 8.0 * s;
            let text_h = rows.iter().map(|(galley, _)| galley.size().y).sum::<f32>()
                + gap * rows.len().saturating_sub(1) as f32;
            let layout = review_layout(view, s, wanted, text_h, true);
            let can_interact = ready && ui.is_enabled() && !bp.focus.moved && !bp.launch_dialog
                && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
                && !bp.osk_open() && super::super::handoff::focused(ui.ctx());
            let chrome = zoo::paint_d01_modal_shell(ui, view, layout.card, 1.0, s, can_interact);
            let scroll_delta = if can_interact && layout.body.is_positive() && text_h > layout.body.height() {
                let wheel = if ui.rect_contains_pointer(layout.body) { wheel_scroll } else { 0.0 };
                // Touch/mouse dragging belongs only to this review's body.
                // The separate footer retains its Cancel/Apply hit targets.
                let drag = ui.interact(
                    layout.body,
                    visit.with(("review-body-scroll", picker.review_opened)),
                    egui::Sense::drag(),
                );
                stick_scroll - wheel - drag.drag_delta().y
            } else {
                0.0
            };
            picker.review_scroll =
                review_body_scroll(picker.review_scroll, text_h, layout.body.height(), scroll_delta);
            let painter = ui.painter().with_clip_rect(layout.body);
            let mut cy = layout.body.top() - picker.review_scroll;
            for (galley, ink) in rows {
                let h = galley.size().y;
                painter.galley(pos2(layout.body.left(), cy), galley, ink);
                cy += h + gap;
            }

            // Keep the modal controls on the same layer without borrowing the host Ui mutably.
            let builder = egui::UiBuilder::new()
                .max_rect(view)
                .layer_id(ui.layer_id())
                .style(ui.style().clone())
                .accessibility_parent(ui.unique_id());
            let builder = if ui.is_visible() { builder } else { builder.invisible() };
            let mut buttons = egui::Ui::new(
                ui.ctx().clone(),
                ui.unique_id().with("runtime-review-buttons"),
                builder,
            );
            buttons.set_clip_rect(ui.clip_rect());
            buttons.set_opacity(ui.opacity());
            if !can_interact {
                buttons.disable();
            }
            let cancel_hit = zoo::zoo_focus_button(
                &buttons, &mut bp.focus, cancel, layout.cancel, view, Some(icons::X), labels[0],
                zoo::ZooButtonState::Idle, false, true, s,
            );
            cancel_activated = can_interact && (chrome.dismissed_outside
                || (cancel_hit.activated && cancel_hit.response.is_some() && view.contains_rect(layout.cancel)));
            if let Some(rect) = layout.secondary {
                let secondary_hit = zoo::zoo_focus_button(
                    &buttons, &mut bp.focus, secondary, rect, view,
                    Some(if can_apply { icons::CHECK } else { icons::REFRESH }), labels[1],
                    if can_apply { zoo::ZooButtonState::PrimaryBlue } else { zoo::ZooButtonState::Idle },
                    false, true, s,
                );
                secondary_activated = can_interact && secondary_hit.activated && secondary_hit.response.is_some()
                    && view.contains_rect(rect);
            }
            *y = layout.card.bottom() + 16.0 * s;
        } else {
            heading(ui, f, y, t!("Review launch preference"));
            if picker.save_failed {
                note(ui, f, y, save_error);
            }
            note(ui, f, y, &description(draft));
            if let Some(text) = dependency_notice(draft.issue, f.app.state.link) {
                note(ui, f, y, text);
            }
            if draft.can_apply() {
                note(ui, f, y, t!("Apply saves this choice for this game. Cancel keeps the previous setting."));
            }
            cancel_activated = row(bp, ui, f, y, cancel, icons::X, t!("Cancel"), "", ready);
            if !cancel_activated {
                secondary_activated = row(bp, ui, f, y, secondary,
                    if can_apply { icons::CHECK } else { icons::REFRESH },
                    if can_apply { t!("Apply") } else { t!("Refresh") }, "", ready);
            }
        }
        if cancel_activated {
            refresh = true;
        } else if secondary_activated && !can_apply {
            // Refresh is not Apply. Read the exact old draft through the
            // same bounded worker; the receipt may only reopen an unchanged
            // unavailable review, never authorize a newly usable tool.
            let request = catalog::Request::new(
                id, current.clone(), global.clone(),
                source_seed(bp, f, id, dir), Some(draft.clone()),
            );
            let job = catalog::Job::new(visit, frame, picker.opener, picker.changed, request);
            ui.ctx().data_mut(|d| d.insert_temp(catalog_key, job));
            refresh = true;
        } else if secondary_activated {
            let fresh = Check::read(id, source(bp, f, id, dir), draft.choice.clone());
            let activity = runtime_work(&fresh, &f.app.state, &f.app.local.games, &f.app.local.installations);
            let outcome = apply_dependency_review(draft, &fresh, &picker.saved.choice, &client::app_proton(id),
                picker.draft_dependency, activity, || {
                client::runtime_config::set_compat_tool_if_current(
                    id,
                    picker.saved.choice.as_deref(),
                    draft.choice.as_deref(),
                )
                .is_ok_and(|applied| applied.compat_tool == draft.choice)
            });
            match outcome {
                ApplyReview::Saved => refresh = true,
                ApplyReview::Failed => {
                    picker.save_failed = true;
                    picker.review_scroll = 0.0;
                    ui.ctx().request_repaint();
                }
                // Do not rebind an open confirmation to a new registration,
                // even when that registration has the same key and name.
                ApplyReview::Changed => {
                    picker.changed = true;
                    refresh = true;
                }
                ApplyReview::Rechecked if *draft != fresh => {
                    picker.changed = true;
                    refresh = true;
                }
                ApplyReview::Rechecked => {
                    picker.save_failed = false;
                    picker.review_scroll = 0.0;
                    picker.review_opened = frame;
                    bp.focus.redirect_direction(cancel);
                    ui.ctx().request_repaint();
                }
            }
        }
    } else {
        let (_, native, default, builds) = bp.compat_cache.as_ref().unwrap().clone();
        if picker.changed {
            note(ui, f, y, t!("The launch options changed. Review them again before applying."));
        }
        if picker.save_failed {
            note(ui, f, y, t!("Launch options could not be saved; try again."));
        }
        let view = PickerListView::build(
            &picker,
            native,
            default.as_deref(),
            &builds,
            visit,
            &f.app.state,
            &f.app.local.games,
            &f.app.local.installations,
        );
        if let Some(preferred) = view.preferred {
            bp.preferred = Some(preferred);
        }
        if let (Some(warning), Some(reset_id)) = (&view.warning, view.reset_id) {
            paint_missing_tool_banner(ui, f, y, warning);
            if row(bp, ui, f, y, reset_id, icons::RESTORE, t!("Reset to Automatic"), "", input_ready) {
                // The named tool may have reappeared, the pin changed, or the SD
                // library disappeared since this panel opened. Never clear a stale view.
                let current = client::app_proton(id);
                let fresh = Check::read(id, source(bp, f, id, dir), current.clone());
                if !picker.saved.reset_still_current(&fresh, &current) {
                    refresh = true;
                } else if reset_to_automatic_with(&mut picker.saved, || {
                    client::runtime_config::set_compat_tool_if_current(id, current.as_deref(), None)
                        .is_ok_and(|applied| applied.compat_tool.is_none())
                }) {
                    refresh = true;
                } else {
                    picker.save_failed = true;
                    ui.ctx().request_repaint();
                }
            }
        }
        note(ui, f, y, &view.summary);
        if let Some(text) = view.dependency_notice {
            note(ui, f, y, text);
        }
        if !has_app {
            note(ui, f, y, t!("Aurora checks the launch method when you press Play. Opening Steam requires confirmation each time."));
        }
        note(
            ui,
            f,
            y,
            t!(
                "Proton manages Wine for Windows games. Select a tool to review it. Automatic clears this game’s override and may use the global setting."
            ),
        );
        section_heading(ui, f, y, t!("Launch preference"), false);
        let mut installed_group = false;
        for entry in view.rows {
            if !installed_group
                && entry
                    .choice
                    .as_deref()
                    .is_some_and(|tool| !matches!(tool, client::NATIVE | client::DEFAULT_PROTON))
            {
                section_heading(ui, f, y, t!("Installed Proton versions"), false);
                installed_group = true;
            }
            let icon = if entry.work.active() || entry.unavailable {
                icons::WARNING
            } else if entry.selected {
                icons::CHECK
            } else {
                icons::GEAR
            };
            if row_with_selection(
                bp,
                ui,
                f,
                y,
                entry.item,
                icon,
                &entry.label,
                &entry.status,
                entry.selected,
                input_ready && !entry.work.active(),
            ) && !entry.selected
            {
                let fresh = Check::read(id, source(bp, f, id, dir), entry.choice.clone());
                picker.opener = Some(entry.item);
                let origin = match bp.focus.focused() {
                    Some((rect, Place::Page)) if bp.focus.current == Some(entry.item) => {
                        ReviewOrigin::capture(visit, entry.item, rect, clip)
                    }
                    _ => None,
                };
                ui.ctx().data_mut(|d| {
                    d.remove::<ReviewOrigin>(origin_key);
                    if let Some(origin) = origin { d.insert_temp(origin_key, origin); }
                });
                let shown = entry.shown.and_then(|kind| picker.shown_check(kind));
                let same_source = source_still_current(picker.saved.source.as_ref(), fresh.source.as_ref());
                let still_shown = selection_still_shown(shown, &fresh, same_source);
                let (fresh_work, stamp) = runtime_work(&fresh, &f.app.state, &f.app.local.games, &f.app.local.installations);
                if !fresh_work.active() && still_shown {
                    picker.draft_dependency = Some(stamp);
                    picker.changed = false;
                    picker.save_failed = false;
                    picker.review_scroll = 0.0;
                    picker.review_opened = frame;
                    picker.draft = Some(fresh);
                } else {
                    picker.changed = true;
                    refresh = true;
                }
                bp.focus.current = None;
                ui.ctx().request_repaint();
                break;
            }
        }
        let refresh_id = view.refresh_id;
        if picker.draft.is_none() && !refresh
            && row(bp, ui, f, y, refresh_id, icons::REFRESH, t!("Refresh"), "", input_ready)
        {
            picker.changed = false;
            refresh = true;
        }
        if let Some(opener) = return_to {
            // The exact opener or the recovery action must register in the
            // actual new list. The retired review's input cannot reach it.
            restore_review_origin(bp, ui, visit, opener, refresh_id, origin_key, clip);
        }
        if picker.draft.is_none() && !refresh && picker.saved.source.is_some() {
            // Both input methods arm the same row against the preset it painted.
            let shown = device_emulation::effective_policy(id);
            *y += 12.0 * f.s;
            section_heading(ui, f, y, t!("Device emulation preset"), false);
            if picker.device_error {
                note(ui, f, y, t!("Could not save settings."));
            }
            for text in device_emulation_notes(shown.preset).into_iter().flatten() {
                note(ui, f, y, text);
            }
            let mut activated = false;
            for preset in SELECTABLE_DEVICE_PRESETS {
                let selected = shown.preset == preset;
                let item = device_preset_item(visit, shown.preset, preset);
                let icon = if selected { icons::CHECK } else { icons::GEAR };
                let status = if selected { t!("Selected") } else { "" };
                if row(bp, ui, f, y, item, icon, device_preset_label(preset), status, input_ready && !activated)
                    && !selected
                {
                    activated = true;
                    let live_source = source(bp, f, id, dir);
                    let same_source = source_still_current(picker.saved.source.as_ref(), live_source.as_ref().ok());
                    picker.device_error = save_painted_preset(same_source, &shown, preset, |expected, change|
                        device_emulation::save_device_preference(id, expected, change)).is_err();
                    picker.aux_return = Some(AuxReturn::Preset(preset));
                    ui.ctx().request_repaint();
                }
            }
            if let Some(AuxReturn::Preset(preset)) = aux_return {
                let target = device_preset_item(visit, shown.preset, preset);
                if bp.focus.exists(target) {
                    restore_picker_focus(bp, ui, target);
                }
            }
        }
    }
    if !editing && !refresh && picker.saved.source.is_some() && picker.draft.is_none() {
        use crate::bigpicture::settings::game_input;
        let shown = game_input::virtual_target_row_value(id);
        let before = game_input::per_game_virtual_target_override(id);
        let target = visit.with(("virtual-controller", before, &shown));
        if row(bp, ui, f, y, target, icons::CONTROLLER,
            t!("Virtual controller target"), &shown, input_ready) {
            let live_source = source(bp, f, id, dir);
            if !source_still_current(picker.saved.source.as_ref(), live_source.as_ref().ok())
                || game_input::per_game_virtual_target_override(id) != before
                || game_input::virtual_target_row_value(id) != shown
                || game_input::cycle_virtual_target_with_global(id, 1) == before
            {
                note(ui, f, y, t!("Could not save controller settings."));
            }
            picker.aux_return = Some(AuxReturn::VirtualController);
            ui.ctx().request_repaint();
        }
        if matches!(aux_return, Some(AuxReturn::VirtualController)) && bp.focus.exists(target) {
            restore_picker_focus(bp, ui, target);
        }
    }
    if refresh {
        picker.draft = None;
        picker.draft_dependency = None;
        picker.save_failed = false;
        bp.compat_cache = None;
        bp.odin_display_cache = None;
        ui.ctx().request_repaint();
    }
    let show_display = !editing && !refresh && picker.draft.is_none() && picker.saved.source.is_some();
    picker.seen_frame = frame;
    ui.ctx().data_mut(|d| d.insert_temp(key, picker));
    show_display
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m56c_catalog_alias_collision_and_mount_refresh_retire_the_exact_choice() {
        let arm = ("proton_11-arm64", 4_628_740, true);
        let x86 = ("proton_11", 4_628_710, false);
        let alias_collision = ("proton11_arm64", 902, false);
        let alternative = ("fixture-alternative-arm64", 903, true);
        let pin = Some(arm.0.to_owned());
        let (initial, source) = auto_resolver_fixture(Some(arm.0), &[arm, x86, alternative]);
        let old = initial.check(source.clone(), pin.clone(), None);
        assert!(old.can_apply());
        let old_rows = initial.catalog_rows(&source);
        let old_index = old_rows.iter().position(|r| r.check.choice == pin).unwrap();
        assert_eq!(&old_rows[old_index].check, &old);
        let old_visit = Id::unique(("runtime", 42, 1));
        let old_focus = catalog_focus_id(old_visit, old.choice.as_deref(), old.witness.as_ref());

        // A competing registration just appeared with the same friendly name
        // and a documented alias. It has no verified ARM64 payload.
        let (mut changed, _) = auto_resolver_fixture(Some(arm.0), &[alternative, x86, arm, alias_collision]);
        let unavailable = changed.check(source.clone(), pin.clone(), None);
        assert_eq!(unavailable.choice, pin);
        assert_eq!(unavailable.issue, Some(Issue::AmbiguousTool), "alias collision must fail closed");
        assert!(!unavailable.can_apply());
        changed.registry.reverse();
        assert_eq!(changed.check(source.clone(), pin.clone(), None), unavailable,
            "registry discovery order cannot resolve a contested alias");
        let automatic = changed.check(source.clone(), None, None);
        assert_eq!(automatic.tool.as_ref().map(|t| t.name.as_str()), Some(alternative.0));
        assert!(automatic.witness.as_ref().unwrap().arm64);
        let (no_arm, _) = auto_resolver_fixture(Some(arm.0), &[arm, alias_collision, x86]);
        let auto_empty = no_arm.check(source.clone(), None, None);
        assert!(auto_empty.tool.is_none() && auto_empty.witness.is_none());
        assert_eq!(auto_empty.issue, Some(Issue::Empty));
        let forced_default = no_arm.check(source.clone(), Some(client::DEFAULT_PROTON.into()), None);
        assert_eq!(forced_default.issue, Some(Issue::Empty));
        assert!(forced_default.tool.is_none() && !forced_default.can_apply());
        assert_eq!(changed.check(source.clone(), Some(x86.0.into()), None).issue, Some(Issue::Architecture));
        let rows = changed.catalog_rows(&source);
        let keys: Vec<_> = rows.iter().map(|r| r.check.choice.as_deref().unwrap()).collect();
        let idx = keys.iter().position(|&k| k == arm.0).unwrap();
        assert_ne!(idx, old_index, "a changed catalog is not the previous numeric index");
        assert_eq!(rows[idx].check, unavailable);
        assert_eq!(rows.iter().map(|r| &r.label).collect::<std::collections::HashSet<_>>().len(), rows.len());
        assert!(!selection_still_shown(Some(&old), &unavailable, true));
        let mut writes = 0;
        assert_eq!(apply_review(&old, &unavailable, &pin, &pin, || { writes += 1; true }), ApplyReview::Changed);
        assert_eq!(writes, 0);
        assert!(catalog::unchanged_review(Some(&old), Some(unavailable.clone())).is_none());
        assert_eq!(catalog::unchanged_review(Some(&unavailable), Some(unavailable.clone())), Some(unavailable.clone()));
        assert_eq!(review_secondary(&unavailable, &unavailable, &pin, &pin,
            || { writes += 1; true }), ApplyReview::Rechecked);
        assert_eq!(writes, 0);

        // A later directory refresh removes the competing alias and repairs
        // the original key. The row is newly usable but must not turn a
        // read-only recheck into an Apply. The returned opener is new evidence.
        let (repaired, _) = auto_resolver_fixture(Some(arm.0), &[x86, alternative, arm]);
        let repaired = repaired.check(source.clone(), pin.clone(), None);
        assert!(repaired.can_apply());
        assert_eq!(repaired.choice, pin);
        assert_ne!(old.witness, repaired.witness, "synthetic distinct installation object");
        assert!(catalog::unchanged_review(Some(&unavailable), Some(repaired.clone())).is_none());
        assert!(!selection_still_shown(Some(&unavailable), &repaired, true));
        let new_focus = catalog_focus_id(old_visit, repaired.choice.as_deref(), repaired.witness.as_ref());
        let refresh = old_visit.with("refresh");
        assert_ne!(old_focus, new_focus);
        assert_eq!(review_return_row(old_focus, refresh, |id| id == new_focus || id == refresh), Some(refresh));
        assert_eq!(apply_review(&old, &repaired, &pin, &pin, || { writes += 1; true }), ApplyReview::Changed);
        assert_eq!(writes, 0);

        // Same registration, remounted library: the exact source/visit is
        // independent of the tool's friendly name and available state.
        let mut value = serde_json::to_value(&source.volume).unwrap();
        value["mount"] = serde_json::json!(2);
        value["unique_mount"] = serde_json::json!(2);
        let moved_source = Source { volume: serde_json::from_value(value).unwrap(), native: source.native };
        assert!(!source_still_current(Some(&source), Some(&moved_source)));
        assert!(!selection_still_shown(Some(&repaired), &repaired, false));
        let new_visit = Id::unique(("runtime", 42, 2));
        assert!(!picker_continues(old_visit, new_visit, 20, 21));
        assert!(!picker_input_ready(0, 21, 21, false));
        assert!(!picker_input_ready(0, 21, 22, true));
        assert!(picker_input_ready(0, 21, 22, false));
        assert!(selection_still_shown(Some(&repaired), &repaired, true));
        assert_eq!(apply_review(&repaired, &repaired, &pin, &pin, || { writes += 1; true }), ApplyReview::Saved);
        assert_eq!(writes, 1, "only a freshly rechecked explicit confirmation may write");
    }


    #[test]
    fn w51_runtime_long_version_and_status_keep_complete_stable_row_bounds() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let prefix = "Synthetic-Proton-very-long-identical-build-prefix-".repeat(2);
        let a = format!("{}-aarch64", &prefix[..80]);
        let b = format!("{}-other-arm64", &prefix[..80]);
        let status = "Selected compatibility tool";
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0, 1.25, 1.42, 1.5] {
                for width in [360.0, 644.0] {
                    for label in [&a, &b] {
                        let text = runtime_row_text(ui.painter(), width, s, label, status);
                        assert_eq!(text.normal.job.text.as_str(), label.as_str());
                        assert_eq!(text.emphasized.job.text.as_str(), label.as_str());
                        assert!(!text.normal.elided && !text.emphasized.elided);
                        assert!(text.normal.rows.len() > 1 && text.emphasized.rows.len() > 1);
                        let status_galley = text.status.as_ref().unwrap();
                        assert!(!status_galley.elided);
                        let reserved = if text.stack_status { 0.0 } else { status_galley.size().x + 24.0 * s };
                        let available = width - 62.0 * s - reserved;
                        assert!(text.normal.size().x <= available + 1.0);
                        assert!(text.emphasized.size().x <= available + 1.0);
                        assert!(text.height >= text.block_height + 16.0 * s);
                        assert!(text.height >= 44.0);
                        assert!(text.height < screen.height());
                        if text.stack_status {
                            assert!(text.block_height >= text.label_height + status_galley.size().y + 6.0 * s);
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    fn synthetic_registration(key:&str,app:AppId,arm64:bool,version:u64,issue:Option<Issue>)->CatalogChoice {
        let tool=CompatTool{app_id:Some(app),name:key.into(),display:"Same runtime label".into(),
            dir:PathBuf::from("/synthetic/tool"),runtime_app:None};
        let stamp=FileStamp{device:1,inode:version,mode:0o755,len:120,modified:(17,0),changed:(17,0)};
        let witness=ToolWitness{key:key.into(),app:Some(app),directory:tool.dir.clone(),display:tool.display.clone(),
            arm64,runtime_app:None,script:Some((tool.dir.join("entry"),stamp.clone())),
            command_args:vec![],entry:None,directory_stamp:Some(stamp.clone()),version_stamp:Some(stamp),
            manifest_stamp:None};
        let label=catalog_label(&tool,arm64);
        CatalogChoice{check:Check{choice:Some(key.into()),tool:Some(tool),runtime:None,witness:Some(witness),
            linux:false,issue,source:None},label}
    }


    fn auto_resolver_fixture(
        mapped: Option<&str>, rows: &[(&str, AppId, bool)],
    ) -> (CatalogObservation, Source) {
        use client::runtime_config::CompatToolOrigin::ValveProton;

        let stamp = FileStamp {
            device: 1, inode: 1, mode: 0o755, len: 120, modified: (17, 0), changed: (17, 0),
        };
        let entries: Vec<_> = rows.iter().enumerate().map(|(idx, &(key, app, arm64))| {
            let check = synthetic_registration(key, app, arm64, idx as u64 + 2, None).check;
            let mut tool = check.tool.unwrap();
            tool.dir = PathBuf::from(format!("/synthetic/tool-{idx}"));
            let mut witness = check.witness.unwrap();
            witness.directory = tool.dir.clone();
            let canon_script = tool.dir.join("proton");
            witness.script = Some((canon_script.clone(), stamp.clone()));
            let seal = EntrySeal {
                dir: tool.dir.clone(), directory_stamp: Some(stamp.clone()), script: None,
                command_args: vec![], version_seal: None, manifest_seal: None, vdf_seals: vec![],
                appmanifest_seal: None, payload_seals: [None, None, None, None, None],
                runtime_app: None, runtime_entry: None,
            };
            ObservedEntry {
                canon_dir: tool.dir.clone(), tool, canon_script, runtime: None, witness,
                tool_issue: None, auto_proton_candidate: true, seal,
            }
        }).collect();
        let registry = rows.iter().map(|&(name, _, arm64)| DiscoveredTool {
            name: name.into(), display: "Same runtime label".into(), origin: ValveProton, arm64,
        }).collect();
        let inventory_indices = build_inventory_indices(&entries);
        let revision = CatalogRevision {
            root: ObservedRoot {
                canonical: "/synthetic".into(), root_stamp: stamp.clone(), steamapps_stamp: stamp,
            },
            library_folders_seal: None, config_vdf_seal: None, watched_dirs: vec![], entries: vec![],
        };
        let volume: LibraryId = serde_json::from_value(serde_json::json!({
            "root":"/synthetic", "canonical":"/synthetic", "boot":"fixture", "mount":1,
            "unique_mount":1, "mount_point":"/synthetic", "device":1, "root_inode":2,
            "apps_inode":3, "apps_device":1
        })).unwrap();
        (CatalogObservation { mapped: mapped.map(str::to_owned), registry, entries, inventory_indices, revision },
            Source { volume, native: Some((false, true)) })
    }

    #[test]
    fn w53_installed_automatic_runtime_uses_launch_mapping_and_stable_fallback() {
        use client::runtime_config::{AppRuntimeConfig, BinaryKind, EffectiveRuntime, ResolveInput, resolve_runtime};
        let x86 = ("proton_11", 4_628_710, false);
        let arm = ("proton_11-arm64", 4_628_740, true);
        let faster = ("proton-experimental-arm64", 4_427_310, true);
        let a = ("fixture-arm-alpha", 101, true);
        let z = ("fixture-arm-zeta", 102, true);
        let duplicate = ("proton11_arm64", 103, true);
        for (rows, mapped, expected) in [
            (vec![x86, arm], Some("4628710"), Some(arm.0)),
            (vec![faster, arm], Some("4628740"), Some(arm.0)),
            (vec![x86], Some("proton_11"), None),
            (vec![z, x86, a], Some("missing"), Some(a.0)),
            (vec![a, x86, z], None, Some(a.0)),
            (vec![arm, duplicate, z], Some("4628740"), Some(z.0)),
        ] {
            let (obs, source) = auto_resolver_fixture(mapped, &rows);
            for choice in [None, Some(client::DEFAULT_PROTON)] {
                let ui = obs.check(source.clone(), choice.map(str::to_owned), None);
                assert_eq!(ui.tool.as_ref().map(|tool| tool.name.as_str()), expected);
                assert_eq!(ui.issue, if expected.is_none() { Some(Issue::Empty) } else { None });
                assert_eq!(ui.choice.as_deref(), choice);
                let config = AppRuntimeConfig { compat_tool: choice.map(str::to_owned), ..Default::default() };
                let resolution = resolve_runtime(&ResolveInput {
                    binary: BinaryKind::WindowsX64ViaProtonFex, has_native_build: false,
                    has_windows_build: true, config: &config, global_proton: None,
                    discovered_tools: &obs.registry, steam_default_tool: mapped,
                    steam_forced_tool: false, has_steam_drm: false, anti_cheat: None,
                    verified_guest_pair_present: false,
                }, true);
                let launch = match &resolution.effective {
                    EffectiveRuntime::WindowsViaProton { tool_name, .. } => Some(tool_name.as_str()),
                    EffectiveRuntime::Unavailable { .. } => None,
                    other => panic!("unexpected runtime for Windows-only fixture: {other:?}"),
                };
                assert_eq!(launch, expected);
            }
        }
    }

    #[test]
    fn w53_installed_automatic_runtime_keeps_explicit_and_local_witnesses_fail_closed() {
        let x86 = ("proton_11", 4_628_710, false);
        let arm = ("proton_11-arm64", 4_628_740, true);
        let (mut obs, mut source) = auto_resolver_fixture(Some("4628710"), &[x86, arm]);
        let pinned = obs.check(source.clone(), Some(x86.0.into()), None);
        assert_eq!(pinned.issue, Some(Issue::Architecture));
        assert!(!pinned.can_apply());
        let global_x86 = obs.check(source.clone(), Some(client::DEFAULT_PROTON.into()), Some(x86.0));
        assert_eq!(global_x86.issue, Some(Issue::Architecture));
        assert!(!global_x86.can_apply());
        let removed_global = obs.check(source.clone(), Some(client::DEFAULT_PROTON.into()), Some("removed"));
        assert_eq!(removed_global.issue, Some(Issue::Global));
        assert!(removed_global.tool.is_none());
        assert!(!removed_global.can_apply());

        obs.entries[1].tool_issue = Some(Issue::Access);
        let no_access = obs.check(source.clone(), Some(client::DEFAULT_PROTON.into()), None);
        assert_eq!(no_access.tool.as_ref().map(|tool| tool.name.as_str()), Some(arm.0));
        assert_eq!(no_access.issue, Some(Issue::Access));
        assert!(!no_access.can_apply());
        obs.entries[1].auto_proton_candidate = false;
        let not_proton = obs.check(source.clone(), Some(client::DEFAULT_PROTON.into()), None);
        assert_eq!(not_proton.issue, Some(Issue::Empty));
        assert!(not_proton.tool.is_none());

        source.native = Some((true, false));
        let native = obs.check(source, None, Some("removed"));
        assert!(native.linux);
        assert!(native.tool.is_none() && native.issue.is_none());
    }

    #[test]
    fn w52_runtime_dependency_queue_and_update_never_rebind_same_label_or_old_review() {
        use model::{DownloadPhase, DownloadStatus, InstallState};
        let arm = synthetic_registration("proton_11-arm64", 4628740, true, 1, None);
        let x86 = synthetic_registration("proton_11", 4628710, false, 2, Some(Issue::Architecture));
        let mut state = client::State::default();
        let app = arm.check.tool.as_ref().unwrap().app_id.unwrap();
        let xapp = x86.check.tool.as_ref().unwrap().app_id.unwrap();
        assert_eq!(arm.check.tool.as_ref().unwrap().display, x86.check.tool.as_ref().unwrap().display);
        assert!(arm.label.contains("ARM64") && x86.label.contains("x86-64"));
        let mut copy = model::InstalledGame {
            app_id: app, name: "Synthetic".into(),
            install_dir: arm.check.tool.as_ref().unwrap().dir.clone(),
            library: "/synthetic/library".into(), size_on_disk: 4096,
            last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: InstallState::Installed,
        };
        let first = runtime_work(&arm.check, &state, std::slice::from_ref(&copy), &[]);
        assert_eq!(first.0, RuntimeWork::Idle);
        assert!(review_dependency_current(Some(first.1), first));
        assert_eq!(runtime_row_status(Some(&arm.check), first.0, false), t!("Installed"));
        assert_eq!(runtime_row_status(Some(&x86.check), RuntimeWork::Idle, false), issue_text(Issue::Architecture));
        let pin = Some("old-pin".to_owned());
        assert_eq!(apply_dependency_review(&arm.check,&arm.check,&pin,&pin,Some(first.1),first,||true),
            ApplyReview::Saved);
        // A queued runtime is covered before any progress receipt and cannot
        // be confused with the other architecture or the owning game (42).
        state.download_queue.push(app);
        state.downloads.insert(app, DownloadStatus {app_id:app,phase:DownloadPhase::Failed,..Default::default()});
        let queued = runtime_work(&arm.check,&state,std::slice::from_ref(&copy),&[]);
        assert_eq!(queued.0, RuntimeWork::Queued);
        assert_eq!(runtime_work(&x86.check,&state,&[],&[]).0, RuntimeWork::Idle);
        assert!(!pending_operation(&state,42));
        assert_eq!(apply_dependency_review(&arm.check,&arm.check,&pin,&pin,Some(first.1),queued,
            ||panic!("old selected runtime cannot be applied")), ApplyReview::Changed);
        state.download_queue.clear();
        state.downloads.get_mut(&app).unwrap().phase=DownloadPhase::Downloading;
        let downloading=runtime_work(&arm.check,&state,std::slice::from_ref(&copy),&[]);
        assert_eq!(downloading.0,RuntimeWork::Downloading);
        assert!(runtime_row_status(Some(&arm.check),downloading.0,true).contains(t!("Downloading")));
        copy.size_on_disk=8192; // in-flight bytes don't reset the catalog every paint
        assert_eq!(runtime_work(&arm.check,&state,std::slice::from_ref(&copy),&[]),downloading);
        state.downloads.get_mut(&app).unwrap().phase=DownloadPhase::Done;
        copy.last_updated=Some(2);
        let completed=runtime_work(&arm.check,&state,std::slice::from_ref(&copy),&[]);
        assert_eq!(completed.0,RuntimeWork::Idle);
        assert!(!review_dependency_current(Some(first.1),completed));
        assert!(review_dependency_current(Some(completed.1),completed));
        // Fresh A against the new exact item is possible; old confirmation
        // (even on a sibling with the same friendly label) cannot call save.
        let visit=Id::new(("game",42,1));
        let other_visit=Id::new(("game",43,2));
        assert_ne!(catalog_focus_id(visit,arm.check.choice.as_deref(),arm.check.witness.as_ref()),
            catalog_focus_id(visit,x86.check.choice.as_deref(),x86.check.witness.as_ref()));
        assert!(!picker_continues(visit,other_visit,8,9));
        assert!(!picker_input_ready(0,9,9,false));
        assert_eq!(apply_dependency_review(&arm.check,&x86.check,&pin,&pin,Some(completed.1),
            runtime_work(&x86.check,&state,&[],&[]),||panic!("sibling app not selected")),ApplyReview::Changed);
        state.download_queue.push(xapp);
        copy.state=InstallState::UpdateRequired;
        assert_eq!(runtime_work(&arm.check,&state,std::slice::from_ref(&copy),&[]).0,RuntimeWork::UpdateRequired);
        assert_eq!(runtime_row_status(Some(&arm.check),RuntimeWork::UpdateRequired,false),t!("Update required"));
    }

    #[test]
    fn w52_runtime_dependency_uses_exact_container_copy_and_distinguishes_manifest_update() {
        use model::InstallState;
        let mut chosen=synthetic_registration("synthetic-container", 700,true,1,None).check;
        chosen.tool.as_mut().unwrap().runtime_app=Some(701);
        chosen.witness.as_mut().unwrap().runtime_app=Some(701);
        chosen.runtime=Some("/synthetic/slr/_v2-entry-point".into());
        let mut runtime=model::InstalledGame {
            app_id:701, name:"Synthetic container".into(), install_dir:"/synthetic/slr".into(),
            library:"/synthetic/library".into(), size_on_disk:100, last_updated:Some(1),
            last_update_bytes:None,last_played:None,playtime_minutes:None,state:InstallState::UpdateRequired,
        };
        let mut adjacent=runtime.clone();
        adjacent.install_dir="/synthetic/sibling-slr".into();
        adjacent.state=InstallState::Downloading;
        let mut state=client::State::default();
        let update=runtime_work(&chosen,&state,std::slice::from_ref(&runtime),std::slice::from_ref(&adjacent));
        assert_eq!(update.0,RuntimeWork::UpdateRequired);
        state.download_queue.push(701);
        assert_eq!(runtime_work(&chosen,&state,std::slice::from_ref(&runtime),&[]).0,RuntimeWork::Queued);
        state.download_queue.clear();
        runtime.state=InstallState::Downloading;
        assert_eq!(runtime_work(&chosen,&state,std::slice::from_ref(&runtime),&[]).0,RuntimeWork::Downloading);
        runtime.state=InstallState::Installed;
        runtime.last_updated=Some(2);
        let ready=runtime_work(&chosen,&state,std::slice::from_ref(&runtime),std::slice::from_ref(&adjacent));
        assert_eq!(ready.0,RuntimeWork::Idle); // adjacent copy is not the chosen container
        assert_ne!(ready.1,update.1);
        let removed=synthetic_registration("synthetic-container",700,true,2,Some(Issue::Runtime)).check;
        assert_eq!(runtime_row_status(Some(&removed),RuntimeWork::Idle,false),t!("Unavailable"));
    }

    #[test]
    fn w52_runtime_catalog_sorts_usable_and_disambiguates_version_not_label() {
        let prefix="Synthetic-Proton-long-registration-".repeat(3);
        let arm=synthetic_registration(&format!("{prefix}arm"),4628740,true,2,None);
        let x86=synthetic_registration(&format!("{prefix}x86"),4628710,false,3,None);
        let missing=synthetic_registration(&format!("{prefix}missing"),42,true,4,Some(Issue::Runtime));
        let second=synthetic_registration(&format!("{prefix}second"),43,true,5,None);
        let rows=finish_catalog_rows(vec![missing,x86,arm,second]);
        assert_eq!(rows.len(),4);
        assert!(rows[0].check.issue.is_none()&&rows[1].check.issue.is_none());
        assert!(rows[0].check.witness.as_ref().unwrap().arm64&&rows[1].check.witness.as_ref().unwrap().arm64);
        assert!(rows[2].label.contains("x86-64")&&!rows[2].label.contains("ARM64"));
        assert_eq!(rows[3].check.issue,Some(Issue::Runtime));
        assert_ne!(rows[0].label,rows[1].label);
        assert!(rows[0].label.contains(rows[0].check.choice.as_ref().unwrap().as_str()));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,720.0))),
            ..Default::default()},|ui|{
            for s in [1.0,1.25,1.42,1.5] {
                for row in &rows{
                    let layout=runtime_row_text(ui.painter(),360.0,s,&row.label,t!("Unavailable"));
                    assert!(!layout.normal.elided&&!layout.emphasized.elided);
                    assert_eq!(layout.normal.text(),row.label.as_str());
                    assert!(layout.height>=layout.block_height+16.0*s);
                }
            }
        });
        textures.finish(&mut out);
    }


    #[test]
    fn m54i_version_refresh_and_reopen_use_exact_compatibility_key() {
        let older = synthetic_registration("fixture-proton9-2-arm64", 101, true, 1, None);
        let saved = synthetic_registration("fixture-proton9-10-arm64", 102, true, 2, None).check;
        let current = synthetic_registration("fixture-proton9-10-arm64", 102, true, 2, None);
        let added = synthetic_registration("fixture-proton10-1-arm64", 103, true, 3, None);
        let unrelated = synthetic_registration("fixture-experimental", 104, true, 4, None);
        let unavailable = synthetic_registration("fixture-proton99-1-arm64", 105, true, 5, Some(Issue::Missing));
        let x86 = synthetic_registration("fixture-proton100-1-x86_64", 106, false, 6, None);
        let view = |rows| {
            let rows = finish_catalog_rows(rows);
            let builds: Vec<_> = rows.into_iter()
                .map(|row| (row.check.choice.unwrap(), row.label))
                .collect();
            compatibility_choices(Some((false, true)), None, &builds)
                .into_iter().map(|(key, label)| (key.map(str::to_owned), label)).collect::<Vec<_>>()
        };
        let keys = |rows: &[(Option<String>, String)]| rows.iter()
            .skip(2).map(|(key, _)| key.clone().unwrap()).collect::<Vec<_>>();
        let initial = view(vec![older.clone(), unrelated.clone(), current.clone()]);
        assert_eq!(keys(&initial), ["fixture-proton9-10-arm64", "fixture-experimental", "fixture-proton9-2-arm64"]);
        let removed = view(vec![older.clone(), unrelated.clone(), added.clone(), unavailable.clone(), x86.clone()]);
        assert_eq!(keys(&removed), ["fixture-proton10-1-arm64", "fixture-experimental", "fixture-proton9-2-arm64",
            "fixture-proton100-1-x86_64", "fixture-proton99-1-arm64"]);
        assert!(!removed.iter().any(|(key, _)| saved.matches(key.as_deref())));
        let reopened = view(vec![older.clone(), unrelated, current, added, unavailable, x86]);
        assert_eq!(keys(&reopened)[..4],
            ["fixture-proton10-1-arm64", "fixture-experimental", "fixture-proton9-10-arm64", "fixture-proton9-2-arm64"]);
        let matched: Vec<_> = reopened.iter().filter(|(key, _)| saved.matches(key.as_deref())).collect();
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].0.as_deref(), saved.choice.as_deref());

        let old_visit = Id::new("m54i-before-cancel");
        let next_visit = Id::new("m54i-after-cancel");
        assert!(!picker_continues(old_visit, next_visit, 2, 3));
        assert!(!picker_continues(old_visit, old_visit, 2, 4));
        let removed_opener = catalog_focus_id(old_visit, older.check.choice.as_deref(), older.check.witness.as_ref());
        let refresh = next_visit.with("refresh");
        let surviving = catalog_focus_id(next_visit, saved.choice.as_deref(), saved.witness.as_ref());
        assert_ne!(removed_opener, surviving);
        assert_eq!(review_return_row(removed_opener, refresh, |id| id == refresh || id == surviving), Some(refresh));
        let unavailable = synthetic_registration("fixture-proton9-10-arm64", 102, true, 2, Some(Issue::Missing)).check;
        assert!(catalog::unchanged_review(Some(&unavailable), None).is_none());
        assert!(catalog::unchanged_review(Some(&unavailable), Some(saved)).is_none());
    }

    #[test]
    fn w53_runtime_refresh_disambiguates_predecorated_labels_without_rebinding_choices() {
        let a = synthetic_registration("fixture-a", 101, true, 1, None);
        let b = synthetic_registration("fixture-b", 102, true, 2, None);
        let mut occupied = synthetic_registration("fixture-occupied", 103, true, 3, None);
        let mut second = synthetic_registration("fixture-second-suffix", 104, true, 4, None);
        assert_eq!(a.label, b.label);
        let colliding = format!("{} (fixture-a)", a.label);
        for (row, display) in [(&mut occupied, colliding.clone()), (&mut second, format!("{colliding} [2]"))] {
            row.check.tool.as_mut().unwrap().display = display.clone();
            row.check.witness.as_mut().unwrap().display = display;
            row.label = catalog_label(row.check.tool.as_ref().unwrap(), true);
        }
        assert_eq!(occupied.label, colliding);
        let labels_by_key = |rows: Vec<CatalogChoice>| {
            finish_catalog_rows(rows).into_iter()
                .map(|row| (row.check.choice.unwrap(), row.label))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let rows = labels_by_key(vec![a.clone(), b.clone(), occupied.clone(), second.clone()]);
        assert_eq!(rows.values().collect::<std::collections::HashSet<_>>().len(), rows.len(),
            "visible rows collide after adding their registration keys: {rows:?}");
        assert_eq!(rows["fixture-occupied"], occupied.label);
        assert_eq!(rows["fixture-second-suffix"], second.label);
        assert!(rows["fixture-a"].contains("fixture-a"));
        assert_eq!(rows, labels_by_key(vec![second, occupied.clone(), b, a.clone()]));
        let visit = Id::new("fixture-visit");
        let opener = catalog_focus_id(visit, a.check.choice.as_deref(), a.check.witness.as_ref());
        let other = catalog_focus_id(visit, occupied.check.choice.as_deref(), occupied.check.witness.as_ref());
        assert_ne!(opener, other);
        assert!(!a.check.matches(occupied.check.choice.as_deref()));
        assert!(!selection_still_shown(Some(&a.check), &occupied.check, true));
        let refresh = visit.with("refresh");
        assert_eq!(review_return_row(opener, refresh, |id| id == other || id == refresh), Some(refresh));
    }

    #[test]
    fn w52_runtime_uses_registered_arm64_identity_not_display_name() {
        use client::runtime_config::CompatToolOrigin::ValveProton;
        let arm = synthetic_registration("proton_11-arm64", 4628740, true, 1, None).check.tool.unwrap();
        let x86 = synthetic_registration("proton_11", 4628710, false, 2, None).check.tool.unwrap();
        let admission = |tool: &CompatTool, arm64| DiscoveredTool {
            name: tool.name.clone(), display: tool.display.clone(), origin: ValveProton, arm64,
        };
        let registry = [admission(&arm, true), admission(&x86, false)];
        assert_eq!(arm.display, x86.display);
        assert_eq!(registration_issue(&registry, &arm, &arm.name, Issue::Missing), None);
        assert_eq!(registration_issue(&registry, &x86, &x86.name, Issue::Missing), Some(Issue::Architecture));
        assert_eq!(registration_issue(&registry, &x86, &arm.name, Issue::Missing), Some(Issue::Architecture));
        let ambiguous = [admission(&arm, true), admission(&arm, true)];
        assert_eq!(registration_issue(&ambiguous, &arm, &arm.name, Issue::Missing), Some(Issue::AmbiguousTool));
    }

    #[test]
    fn w52_runtime_stale_combo_row_cannot_open_a_replacement_review() {
        let old = synthetic_registration("same-runtime", 4628740, true, 1, None).check;
        let replacement = synthetic_registration("same-runtime", 42, true, 2, None).check;
        assert_eq!(old.choice, replacement.choice);
        assert_eq!(old.tool.as_ref().unwrap().display, replacement.tool.as_ref().unwrap().display);
        assert!(selection_still_shown(Some(&old), &old, true));
        assert!(!selection_still_shown(Some(&old), &replacement, true));
        assert!(!selection_still_shown(Some(&old), &old, false));
        let removed = Check::read(42, Err(Issue::Library), old.choice.clone());
        assert!(!source_still_current(None, removed.source.as_ref()));
        assert!(!selection_still_shown(Some(&old), &removed, false));
        assert_eq!(apply_review(&old, &replacement, &None, &None, || panic!("replacement was not chosen")),
            ApplyReview::Changed);
        assert_eq!(apply_review(&old, &removed, &None, &None, || panic!("removed tool was not chosen")),
            ApplyReview::Changed);
    }

    #[test]
    fn w52_runtime_inspects_declared_entry_not_unvalidated_proton_fallback() {
        use std::os::unix::fs::PermissionsExt;
        let fixture=tempfile::tempdir().unwrap();
        let root=fixture.path();
        let dir=root.join("tool");
        std::fs::create_dir(&dir).unwrap();
        let script=dir.join("proton");
        std::fs::write(&script,b"fixture only").unwrap();
        std::fs::set_permissions(&script,std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool=CompatTool{app_id:Some(4628740),name:"synthetic-arm64".into(),display:"Fixture".into(),
            dir:dir.clone(),runtime_app:None};
        let (_,original,issue)=inspect_tool(root,&tool,Issue::Missing);
        assert_eq!(issue,None);
        assert!(original.script.is_some());
        std::fs::write(dir.join("version"),b"second").unwrap();
        let (_,updated,issue)=inspect_tool(root,&tool,Issue::Missing);
        assert_eq!(issue,None);
        assert_ne!(original,updated);
        let manifest=dir.join("toolmanifest.vdf");
        std::fs::write(&manifest,r#""manifest" { "commandline" "../../outside" }"#).unwrap();
        let (_,invalid,issue)=inspect_tool(root,&tool,Issue::Missing);
        assert_eq!(issue,Some(Issue::Missing));
        assert!(invalid.script.is_none());
    }

    #[test]
    fn w52_runtime_same_key_replacement_retires_old_review_and_return_identity() {
        let old=synthetic_registration("proton_same",4628740,true,2,None).check;
        let new=synthetic_registration("proton_same",4628740,true,3,None).check;
        let visit=Id::new("same-account-visit");
        let opener=catalog_focus_id(visit,old.choice.as_deref(),old.witness.as_ref());
        let replacement=catalog_focus_id(visit,new.choice.as_deref(),new.witness.as_ref());
        let refresh=visit.with("refresh");
        assert_ne!(opener,replacement);
        assert_eq!(apply_review(&old,&new,&None,&None,||panic!("stale version may not apply")),ApplyReview::Changed);
        assert_eq!(review_return_row(opener,refresh,|id|id==replacement||id==refresh),Some(refresh));
        assert_eq!(review_return_row(opener,refresh,|id|id==opener),Some(opener));
        assert_eq!(apply_review(&new,&new,&None,&None,||true),ApplyReview::Saved);
        let mut wrong=old.tool.clone().unwrap();
        wrong.app_id=Some(4628710);
        wrong.display="Misleading Proton (ARM64)".into();
        let label=catalog_label(&wrong,false);
        assert!(label.contains("x86-64")&&!label.contains("ARM64"));
    }

    #[test]
    fn w37_runtime_review_keeps_cancel_and_apply_inside_small_scaled_view() {
        let view = Rect::from_min_size(pos2(18.0, 36.0), vec2(644.0, 264.0));
        for s in [1.0, 1.25, 1.42, 1.5] {
            for wanted in [[70.0 * s, 74.0 * s], [290.0 * s, 320.0 * s], [70.0 * s, 300.0 * s]] {
                for can_apply in [false, true] {
                    let layout = review_layout(view, s, wanted, 1100.0 * s, can_apply);
                    assert!(view.contains_rect(layout.card));
                    assert!(layout.card.contains_rect(layout.body));
                    assert!(layout.card.contains_rect(layout.cancel));
                    assert!(layout.body.bottom() <= layout.cancel.top());
                    if let Some(apply) = layout.secondary {
                        assert!(layout.card.contains_rect(apply));
                        assert!(!layout.cancel.intersect(apply).is_positive());
                    }
                    assert_eq!(layout.secondary.is_some(), can_apply);
                    if let Some(action) = layout.secondary
                        && action.top() == layout.cancel.top() {
                        assert!(action.width() + 0.1 >= wanted[0].max(wanted[1]));
                    }
                }
            }
        }
    }

    #[test]
    fn w52_runtime_review_body_scroll_clamps_at_both_ends_without_hiding_footer() {
        let view = Rect::from_min_size(pos2(18.0, 36.0), vec2(644.0, 264.0));
        for s in [1.0, 1.25, 1.42, 1.5] {
            let content = 900.0 * s;
            let layout = review_layout(view, s, [100.0 * s; 2], content, true);
            let body_h = layout.body.height();
            assert!(0.0 < body_h && body_h < content);
            assert_eq!(review_body_scroll(0.0, content, body_h, 50.0), 50.0);
            assert_eq!(review_body_scroll(50.0, content, body_h, -80.0), 0.0);
            let bottom = review_body_scroll(50.0, content, body_h, content);
            assert_eq!(bottom, content - body_h);
            assert_eq!(review_body_scroll(bottom, content, body_h, f32::NAN), bottom);
            assert_eq!(review_body_scroll(bottom, body_h, body_h, 0.0), 0.0);
            assert!(layout.cancel.top() >= layout.body.bottom());
            assert!(layout.secondary.unwrap().top() >= layout.body.bottom());
        }
    }

    #[test]
    fn w37_runtime_review_returns_only_to_registered_row_after_scope_check() {
        let a = Id::unique(("picker", 17, 42, 4));
        let relogin = Id::unique(("picker", 17, 42, 5));
        let other_app = Id::unique(("picker", 17, 43, 4));
        assert!(picker_continues(a, a, 9, 10));
        assert!(!picker_continues(a, a, 9, 11));
        assert!(!picker_continues(a, relogin, 9, 10));
        assert!(!picker_continues(a, other_app, 9, 10));
        assert!(!picker_input_ready(0, 9, 9, false));
        assert!(!picker_input_ready(1, 9, 10, false));
        assert!(!picker_input_ready(0, 9, 10, true));
        assert!(picker_input_ready(0, 9, 10, false));
        let opener = a.with("selection");
        let refresh = a.with("refresh");
        assert_eq!(review_return_row(opener, refresh, |_| true), Some(opener));
        assert_eq!(review_return_row(opener, refresh, |r| r == refresh), Some(refresh));
        assert_eq!(review_return_row(opener, refresh, |_| false), None);
    }

    #[test]
    fn w52_runtime_returns_to_long_list_row_after_short_review_and_catalog_repaint() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = Id::new("runtime-origin-test");
        let visit = key.with(("copy", 7, 12));
        let opener = visit.with("last-catalog-choice");
        let retry = visit.with("refresh");
        let bounds = Rect::from_min_size(pos2(24.0, 70.0), vec2(360.0, 200.0));
        let initial = Rect::from_min_size(pos2(24.0, 194.0), vec2(360.0, 40.0));
        let origin = ReviewOrigin::capture(visit, opener, initial, bounds).unwrap();
        let reloaded = Rect::from_min_size(pos2(24.0, 884.0), vec2(360.0, 70.0));
        let expected_top = bounds.top() + 124.0 / 160.0 * 130.0;
        let input = egui::RawInput { screen_rect: Some(bounds), ..Default::default() };
        let mut bp = BigPicture::default();
        let mut out = ctx.run_ui(input, |ui| {
            ui.ctx().data_mut(|d| d.insert_temp(key, origin));
            let canceled = visit.with("cancel");
            bp.focus.current = Some(canceled);
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(canceled));
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            assert!(!bp.focus.item(ui, opener, reloaded, bounds, Place::Page).activated);
            restore_review_origin(&mut bp, ui, visit, opener, retry, key, bounds);
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.preferred, Some(opener));
            assert!(!bp.focus.moved);
            let sc = bp.scroller("page");
            assert_eq!(sc.pos, 0.0);
            assert!((sc.target - (reloaded.top() - expected_top)).abs() < 0.01);
            assert!(bounds.contains_rect(reloaded.translate(vec2(0.0, -sc.target))));
            assert!(take_review_origin(ui, key).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_runtime_failed_catalog_falls_back_to_retry_without_using_old_geometry() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = Id::new("runtime-failed-origin-test");
        let visit = key.with("session");
        let opener = visit.with("old registration");
        let retry = visit.with("refresh");
        let bounds = Rect::from_min_size(pos2(24.0, 70.0), vec2(360.0, 200.0));
        let rect = Rect::from_min_size(pos2(24.0, 140.0), vec2(360.0, 44.0));
        let origin = ReviewOrigin::capture(visit, opener, rect, bounds).unwrap();
        assert!(origin.target(visit.with("relogin"), opener, rect, bounds, 0.0).is_none());
        assert!(origin.target(visit, retry, rect, bounds, 0.0).is_none());
        assert!(origin.target(visit, opener, rect, bounds, f32::NAN).is_none());
        let mut bp = BigPicture::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
            ui.ctx().data_mut(|d| d.insert_temp(key, origin));
            bp.scroller("page").target = 75.0;
            bp.focus.current = Some(visit.with("review-refresh"));
            bp.focus.begin(ui, None, true);
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            assert!(!bp.focus.item(ui, retry, rect, bounds, Place::Page).activated);
            restore_review_origin(&mut bp, ui, visit, opener, retry, key, bounds);
            assert_eq!(bp.focus.current, Some(retry));
            assert!(bp.focus.moved);
            assert_eq!(bp.scroller("page").target, 75.0);
            assert!(!bp.focus.controller_press_on(retry));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w37_runtime_apply_never_saves_a_stale_choice_or_closes_on_write_failure() {
        let draft = Check { choice: Some("name".into()), tool: None, runtime: None, witness:None,
            linux: false, issue: None, source: None };
        let stale = Check { issue: Some(Issue::Library), ..draft.clone() };
        assert_eq!(apply_review(&draft, &stale, &None, &None, || panic!("stale: no write")),
            ApplyReview::Changed);
        assert_eq!(apply_review(&draft, &draft, &None, &draft.choice, || panic!("old pin: no write")),
            ApplyReview::Changed);
        assert_eq!(apply_review(&draft, &draft, &None, &None, || false), ApplyReview::Failed);
        assert_eq!(apply_review(&draft, &draft, &None, &None, || true), ApplyReview::Saved);
        // Repairing an unavailable tool only refreshes the review. Even
        // when the new source verifies, no preference write is allowed
        // until the distinct, fresh Apply action.
        assert_eq!(review_secondary(&stale, &draft, &None, &None, || panic!("recheck may not write")),
            ApplyReview::Rechecked);
        assert_eq!(review_secondary(&stale, &stale, &None, &None, || panic!("still unavailable")),
            ApplyReview::Rechecked);
        assert_eq!(review_secondary(&draft, &draft, &None, &None, || true), ApplyReview::Saved);
    }

    #[test]
    fn issue_text_covers_every_diagnostic() {
        let issues = [Issue::Storage, Issue::Busy, Issue::Platform, Issue::Architecture, Issue::AmbiguousTool,
            Issue::Library, Issue::Global, Issue::Missing, Issue::Empty, Issue::Runtime,
            Issue::LauncherNotExecutable, Issue::EntryNotExecutable, Issue::Access];
        let labels: std::collections::HashSet<_> = issues.into_iter().map(issue_text).collect();
        assert_eq!(labels.len(), issues.len());
        assert!(!labels.contains(""));
    }

    #[test]
    fn automatic_follows_the_installed_build_but_never_rewrites_a_pin() {
        assert_eq!(route(None, Some((true, false))), Route::Linux);
        assert_eq!(route(Some("custom"), Some((true, false))), Route::WrongBuild);
        assert_eq!(route(Some(client::NATIVE), None), Route::WrongBuild);
        assert_eq!(route(Some(client::NATIVE), Some((false, true))), Route::Linux);
        assert_eq!(route(None, Some((false, true))), Route::Default);
        assert_eq!(route(Some(client::DEFAULT_PROTON), None), Route::Default);
        assert_eq!(route(Some("custom"), None), Route::Named("custom"));
    }

    #[test]
    fn removed_card_disallows_a_reset_from_an_old_missing_tool_banner() {
        let pin = Some("GE-On-Card".to_owned());
        let saved = Check { choice: pin.clone(), tool: None, runtime: None, witness:None,
            linux: false, issue: Some(Issue::Missing), source: None };
        let detached = Check::read(17, Err(storage_issue(StorageError::Unavailable)), pin.clone());
        assert!(saved.can_reset_pin());
        assert_eq!(detached.issue, Some(Issue::Library));
        assert!(!saved.reset_still_current(&detached, &pin));
        assert!(!detached.can_apply());
        assert_eq!(detached.choice, pin);
    }

    #[test]
    fn runtime_and_direct_entry_have_distinct_failures() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        for runtime in [false, true] {
            assert_eq!(problem(Ok(Some(0o755)), runtime), None);
            assert_eq!(problem(Ok(Some(0o644)), runtime), Some(if runtime { Issue::EntryNotExecutable } else { Issue::LauncherNotExecutable }));
            assert_eq!(problem(Err(NotFound.into()), runtime), Some(if runtime { Issue::Runtime } else { Issue::Missing }));
            assert_eq!(problem(Err(PermissionDenied.into()), runtime), Some(Issue::Access));
        }
    }

    #[test]
    fn resolved_alias_is_selected_without_rewriting_it_and_changes_invalidate_apply() {
        let alias = Some("proton11_arm64".to_owned());
        let check = Check {
            choice: alias.clone(),
            tool: Some(CompatTool {
                app_id: Some(4_628_740),
                name: "proton_11-arm64".into(),
                display: "Proton 11".into(),
                dir: "/card/tool".into(),
                runtime_app: Some(4_185_400),
            }),
            runtime: Some("/card/runtime/_v2-entry-point".into()),
            witness:None,
            linux: false,
            issue: None,
            source: None,
        };
        assert!(check.matches(Some("proton_11-arm64")));
        assert!(!check.matches(Some("proton_11")));
        assert_eq!(check.choice, alias);
        let mut newer = check.clone();
        assert!(check.unchanged(&newer, &alias, &alias));
        assert!(!check.unchanged(&newer, &alias, &None));
        newer.runtime = Some("/other/runtime/_v2-entry-point".into());
        assert!(!check.unchanged(&newer, &alias, &alias));
        newer.issue = Some(Issue::Runtime);
        assert!(!newer.can_apply());
        newer.choice = None;
        assert!(!newer.can_apply()); // Missing source must block even an automatic reset.
        let absent = Check::read(7, Err(Issue::Storage), None);
        assert!(!absent.can_apply());
    }

    #[test]
    fn container_checks_script_separately_from_runtime_entry() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        assert_eq!(container_script_issue(Ok(true), Issue::Missing), None);
        assert_eq!(container_script_issue(Ok(false), Issue::Missing), Some(Issue::Missing));
        assert_eq!(container_script_issue(Err(NotFound.into()), Issue::Global), Some(Issue::Global));
        assert_eq!(container_script_issue(Err(PermissionDenied.into()), Issue::Missing), Some(Issue::Access));
    }

    #[test]
    fn runtime_picker_tracks_only_active_operations_for_this_game() {
        let mut state = client::State::default();
        state.downloads.insert(42, model::DownloadStatus {
            app_id: 42, phase: model::DownloadPhase::Verifying, ..Default::default()
        });
        assert!(pending_operation(&state, 42));
        assert!(!pending_operation(&state, 43));
        for phase in [model::DownloadPhase::Done, model::DownloadPhase::Failed] {
            state.downloads.get_mut(&42).unwrap().phase = phase;
            assert!(!pending_operation(&state, 42));
        }
    }

    #[test]
    fn w52_runtime_picker_retires_review_on_same_app_queue_before_first_status() {
        let mut state = client::State::default();
        state.download_queue.push(42);
        assert!(pending_operation(&state, 42));
        assert!(!pending_operation(&state, 43));

        state.downloads.insert(42, model::DownloadStatus {
            app_id: 42, phase: model::DownloadPhase::Failed, ..Default::default()
        });
        assert!(pending_operation(&state, 42)); // old result cannot clear the new queue
        state.download_queue.remove(0);
        state.download_queue.push(43);
        assert!(!pending_operation(&state, 42));
        assert!(pending_operation(&state, 43));

        state.downloads.get_mut(&42).unwrap().phase = model::DownloadPhase::Finishing;
        assert!(pending_operation(&state, 42));
    }

    #[test]
    fn w52_runtime_disarms_the_old_visit_on_update_uninstall_or_back() {
        let base = Id::new(("runtime", 42, 7_u64));
        let dir = Path::new("/synthetic/library/game");
        let mut game = model::InstalledGame {
            app_id: 42, name: "Fixture".into(), install_dir: dir.into(), library: "/synthetic/library".into(),
            size_on_disk: 4096, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let opened = installation_visit(base, Some(&game), 42, dir);
        assert!(picker_continues(opened, opened, 8, 9));
        game.last_updated = Some(2);
        let updated = installation_visit(base, Some(&game), 42, dir);
        assert!(!picker_continues(opened, updated, 8, 9));
        assert!(!picker_continues(opened, installation_visit(base, None, 42, dir), 8, 9));
        let reopened = installation_visit(Id::new(("runtime", 42, 8_u64)), Some(&game), 42, dir);
        assert!(!picker_continues(updated, reopened, 9, 10));
        assert!(!picker_input_ready(0, 10, 10, false));
        assert!(!picker_input_ready(0, 10, 11, true));
        assert!(picker_input_ready(0, 10, 11, false));

        let mut state = client::State::default();
        assert_eq!(operation_block(&state, 42), None);
        state.playing = Some(42);
        assert_eq!(operation_block(&state, 42), Some(Issue::Busy));
        assert_eq!(operation_block(&state, 43), None);
        state.playing = None;
        state.launching = Some(42);
        assert_eq!(operation_block(&state, 42), Some(Issue::Busy));
        state.launching = None;
        state.download_queue.push(42);
        assert_eq!(operation_block(&state, 42), Some(Issue::Storage));
        state.download_queue.clear();
        assert_eq!(operation_block(&state, 42), None);
    }

    #[test]
    fn w52_preset_tap_and_confirm_share_the_painted_policy_and_never_use_a_stale_copy() {
        use DeviceEmulationPreset::*;
        use std::io::ErrorKind;
        let visit = Id::new("device-fixture");
        let shown = DeviceEmulationPolicy::from_preset(SteamDeckLcd);
        let mut updated = DeviceEmulationPolicy::from_preset(SteamDeckOled);
        assert_ne!(device_preset_item(visit, shown.preset, NativeOdin3),
            device_preset_item(visit, updated.preset, NativeOdin3));
        assert_eq!(save_painted_preset(false, &shown, NativeOdin3, |_, _| panic!("wrong install"))
            .unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(save_painted_preset(true, &shown, NativeOdin3, |expected, change| {
            assert_eq!(change, DevicePreferenceChange::Preset(NativeOdin3));
            assert_ne!(expected, &updated);
            Err(ErrorKind::WouldBlock.into())
        }).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(updated.preset, SteamDeckOled);
        let repaint = updated.clone();
        assert!(save_painted_preset(true, &repaint, NativeOdin3, |expected, change| {
            assert_eq!(expected, &updated);
            assert_eq!(change, DevicePreferenceChange::Preset(NativeOdin3));
            updated.preset = NativeOdin3;
            Ok(true)
        }).unwrap());
        assert_eq!(updated.preset, NativeOdin3);
    }

    #[test]
    fn device_emulation_preset_roundtrips_aurora_json_and_preserves_face_layout_and_custom_env() {
        let dir = tempfile::tempdir().unwrap();
        let store_file = dir.path().join(device_emulation::STORE_FILE_NAME);
        let vdf_file = dir.path().join("config.vdf");
        let vdf_original = b"\"InstallConfigStore\" {}\n";
        std::fs::write(&vdf_file, vdf_original).unwrap();

        assert_eq!(
            load_emulation_preset_at(&store_file, 553420),
            DeviceEmulationPreset::NativeOdin3
        );

        save_emulation_preset_at(&store_file, 553420, DeviceEmulationPreset::SteamDeckOled).unwrap();
        save_emulation_preset_at(&store_file, 1091500, DeviceEmulationPreset::SteamDeckLcd).unwrap();
        save_emulation_preset_at(&store_file, 1245620, DeviceEmulationPreset::GenericLinuxHandheld).unwrap();

        let raw = std::fs::read_to_string(&store_file).unwrap();
        assert!(raw.contains("\"steam_deck_oled\""));
        assert!(raw.contains("\"steam_deck_lcd\""));
        assert!(raw.contains("\"generic_linux_handheld\""));

        assert_eq!(
            load_emulation_preset_at(&store_file, 553420),
            DeviceEmulationPreset::SteamDeckOled
        );
        assert_eq!(
            load_emulation_preset_at(&store_file, 1091500),
            DeviceEmulationPreset::SteamDeckLcd
        );
        assert_eq!(
            load_emulation_preset_at(&store_file, 1245620),
            DeviceEmulationPreset::GenericLinuxHandheld
        );

        // Resetting back to NativeOdin3 removes a plain override cleanly.
        save_emulation_preset_at(&store_file, 553420, DeviceEmulationPreset::NativeOdin3).unwrap();
        assert_eq!(
            load_emulation_preset_at(&store_file, 553420),
            DeviceEmulationPreset::NativeOdin3
        );
        assert_eq!(
            load_emulation_preset_at(&store_file, 1091500),
            DeviceEmulationPreset::SteamDeckLcd
        );

        // Saving a preset MUST preserve existing face_layout and custom_env without clobbering.
        let rich = device_emulation::DeviceEmulationPolicy {
            preset: DeviceEmulationPreset::SteamDeckOled,
            face_layout: Some(device_emulation::FaceButtonLayout::Nintendo),
            custom_env: std::collections::BTreeMap::from([("CUSTOM_FLAG".to_owned(), "1".to_owned())]),
        };
        device_emulation::persist_policy_at(&store_file, 730, rich).unwrap();
        save_emulation_preset_at(&store_file, 730, DeviceEmulationPreset::SteamDeckLcd).unwrap();
        let after_lcd = device_emulation::persisted_policy_at(&store_file, 730);
        assert_eq!(after_lcd.preset, DeviceEmulationPreset::SteamDeckLcd);
        assert_eq!(after_lcd.face_layout, Some(device_emulation::FaceButtonLayout::Nintendo));
        assert_eq!(after_lcd.custom_env.get("CUSTOM_FLAG").map(String::as_str), Some("1"));

        save_emulation_preset_at(&store_file, 730, DeviceEmulationPreset::NativeOdin3).unwrap();
        let after_native = device_emulation::persisted_policy_at(&store_file, 730);
        assert_eq!(after_native.preset, DeviceEmulationPreset::NativeOdin3);
        assert_eq!(after_native.face_layout, Some(device_emulation::FaceButtonLayout::Nintendo));
        assert_eq!(after_native.custom_env.get("CUSTOM_FLAG").map(String::as_str), Some("1"));

        // Steam VDF remains untouched.
        assert_eq!(std::fs::read(&vdf_file).unwrap(), vdf_original);
    }

    #[test]
    fn device_emulation_labels_use_contracted_i18n_keys() {
        assert_eq!(device_preset_label(DeviceEmulationPreset::NativeOdin3), t!("Native Odin 3"));
        assert_eq!(device_preset_label(DeviceEmulationPreset::SteamDeckOled), t!("Steam Deck OLED"));
        assert_eq!(device_preset_label(DeviceEmulationPreset::SteamDeckLcd), t!("Steam Deck LCD"));
        assert_eq!(
            device_preset_label(DeviceEmulationPreset::GenericLinuxHandheld),
            t!("Generic Linux handheld")
        );
        assert_eq!(device_preset_label(DeviceEmulationPreset::Custom), t!("Custom"));
        let [base, custom] = device_emulation_notes(DeviceEmulationPreset::Custom);
        assert_eq!(base, Some(t!("Per-game handheld identity override (saved in Aurora JSON only; never modifies Steam VDF and preserves Auto-HDR/LSFG/Vela settings).")));
        assert_eq!(custom, Some(t!("This game currently uses a custom device emulation policy; choosing a preset below replaces it.")));
        for preset in SELECTABLE_DEVICE_PRESETS {
            assert_eq!(device_emulation_notes(preset), [base, None]);
        }
    }

    #[test]
    fn runtime_or_storage_failure_keeps_pin_and_never_steals_repair_focus() {
        let mut saved = Check { choice: Some("GE-fixture".into()), tool: None, runtime: None, witness:None,
            linux: false, issue: Some(Issue::Missing), source: None };
        assert!(saved.can_reset_pin());
        assert!(!saved.prefer_choice(None));
        assert!(!saved.prefer_choice(Some("GE-fixture")));
        assert!(pinned_label("/private/mount/Proton").is_none());
        assert_eq!(pinned_label(&"界".repeat(120)).unwrap().chars().count(), 96);
        assert!(!reset_to_automatic_with(&mut saved, || false));
        assert_eq!(saved.choice.as_deref(), Some("GE-fixture"));
        for issue in [Issue::Library, Issue::Runtime, Issue::Access, Issue::EntryNotExecutable] {
            saved.issue = Some(issue);
            assert!(missing_compat_tool_warning(&saved).is_none());
            assert!(saved.prefer_choice(None));
            assert!(!saved.prefer_choice(Some("GE-fixture")));
            assert_eq!(dependency_notice(Some(issue), client::Link::Offline).is_some(), issue == Issue::Runtime);
            assert!(dependency_notice(Some(issue), client::Link::Online).is_none());
        }
        assert_eq!(storage_issue(StorageError::Unavailable), Issue::Library);
        assert_eq!(storage_issue(StorageError::PermissionDenied), Issue::Access);
        assert_eq!(storage_issue(StorageError::LibraryChanged), Issue::Storage);
        assert!(dependency_notice(Some(Issue::Empty), client::Link::Offline).is_some());
        assert!(dependency_notice(None, client::Link::Offline).is_none());
        assert!(dependency_notice(Some(Issue::Runtime), client::Link::Reconnecting { attempt: 1, retry_in: 1 }).is_none());
        saved.choice = None;
        saved.issue = Some(Issue::Global);
        assert!(!saved.can_reset_pin());
    }

    #[test]
    fn missing_saved_tool_triggers_warning_and_reset_clears_override() {
        let mut saved = Check {
            choice: Some("GE-Proton9-99".to_owned()),
            tool: None,
            runtime: None,
            witness:None,
            linux: false,
            issue: Some(Issue::Missing),
            source: None,
        };
        let warning = missing_compat_tool_warning(&saved).expect("missing tool warning");
        assert!(warning.contains("GE-Proton9-99"));

        let mut cleared = false;
        assert!(reset_to_automatic_with(&mut saved, || {
            cleared = true;
            true
        }));
        assert!(cleared);
        assert!(saved.choice.is_none());
        assert!(saved.issue.is_none());
        assert!(missing_compat_tool_warning(&saved).is_none());
    }

    #[test]
    fn steam_skin_runtime_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_row_colors(true, false),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            steam_row_colors(false, true),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::BLUE_8,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::BLUE_8,
            )
        );
        assert_eq!(
            steam_row_colors(false, false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::BLUE_8,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::GREYNEUTRAL_11,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("runtime-choice-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 54.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }

    #[test]
    fn w53_runtime_wine_cellar_missing_added_version_change_and_game_switch_readback() {
        use client::runtime_config::CompatToolOrigin::{CustomCompatTool, ValveProton};
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();

        let make_tool = |name: &str, display: &str, app_id: Option<AppId>| -> CompatTool {
            use std::os::unix::fs::PermissionsExt;
            let dir = root.join(name.trim());
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("proton");
            std::fs::write(&script, b"fixture").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            CompatTool { app_id, name: name.into(), display: display.into(), dir, runtime_app: None }
        };

        let wc_arm = make_tool("WineCellar-Proton-11-arm64", "Wine Cellar Proton 11", None);
        let x86 = make_tool("proton_11", "Proton 11 (ARM64)", Some(4_628_710));
        let blank = CompatTool {
            app_id: None,
            name: "   ".into(),
            display: "   ".into(),
            dir: root.join("blank"),
            runtime_app: None,
        };
        let volume: LibraryId = serde_json::from_value(serde_json::json!({
            "root":"/synthetic-library","canonical":"/synthetic-library","boot":"fixture",
            "mount":1,"unique_mount":1,"mount_point":"/synthetic-library",
            "device":1,"root_inode":2,"apps_inode":3,"apps_device":1
        })).unwrap();
        let src = Source { volume, native: Some((false, true)) };
        let registry = [
            DiscoveredTool {
                name: wc_arm.name.clone(),
                display: wc_arm.display.clone(),
                origin: CustomCompatTool,
                arm64: true,
            },
            DiscoveredTool {
                name: x86.name.clone(),
                display: x86.display.clone(),
                origin: ValveProton,
                arm64: false,
            },
        ];

        // Blank item is excluded; ARM64 Wine Cellar tool is usable and sorted first;
        // x86 Proton is blocked from applying and never carries an ARM64 label.
        let rows = catalog_rows(root, &src, vec![blank, x86.clone(), wc_arm.clone()], &registry);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].check.choice.as_deref(), Some("WineCellar-Proton-11-arm64"));
        assert!(rows[0].check.can_apply());
        assert!(rows[0].label.contains("ARM64"));
        assert_eq!(rows[1].check.choice.as_deref(), Some("proton_11"));
        assert_eq!(rows[1].check.issue, Some(Issue::Architecture));
        assert!(!rows[1].check.can_apply());
        assert!(rows[1].label.contains("x86-64") && !rows[1].label.contains("ARM64"));

        // Terminal unavailable review for x86 tool never writes on secondary action.
        assert_eq!(
            review_secondary(&rows[1].check, &rows[1].check, &None, &None, || {
                panic!("x86 Proton must never be saved")
            }),
            ApplyReview::Rechecked
        );

        // Installed list version change (new version file) invalidates open review and opener ID.
        let before = rows[0].check.clone();
        std::fs::write(wc_arm.dir.join("version"), b"11.0-2").unwrap();
        let after_rows = catalog_rows(root, &src, vec![wc_arm.clone()], &registry);
        let after = after_rows[0].check.clone();
        assert_ne!(before.witness, after.witness);
        assert_eq!(
            apply_review(&before, &after, &None, &None, || panic!("changed version must re-review")),
            ApplyReview::Changed
        );
        let visit_a = Id::new(("game", 101_u32, 1_u64));
        let visit_b = Id::new(("game", 202_u32, 1_u64));
        let opener = catalog_focus_id(visit_a, before.choice.as_deref(), before.witness.as_ref());
        let updated = catalog_focus_id(visit_a, after.choice.as_deref(), after.witness.as_ref());
        let refresh = visit_a.with("refresh");
        assert_ne!(opener, updated);
        assert_eq!(review_return_row(opener, refresh, |id| id == updated || id == refresh), Some(refresh));

        // Missing Wine Cellar tool triggers warning and reset; switching games drops old visit.
        let mut missing = Check {
            choice: Some("WineCellar-Removed-arm64".into()),
            tool: None,
            runtime: None,
            witness: None,
            linux: false,
            issue: Some(Issue::Missing),
            source: Some(src),
        };
        assert!(missing.can_reset_pin());
        assert!(missing_compat_tool_warning(&missing).is_some_and(|w| w.contains("WineCellar-Removed-arm64")));
        assert!(reset_to_automatic_with(&mut missing, || true));
        assert!(missing.choice.is_none());
        assert!(!picker_continues(visit_a, visit_b, 10, 11));
    }
}
