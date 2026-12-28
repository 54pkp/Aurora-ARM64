//! Read-only preflight for standalone Odin launches. A missing mount or a
//! missing selected tool must stop before Workshop, cloud and prefix setup.
use model::LaunchOption;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::PrepareFailure;

/// A descriptor pins the original filesystem entry across async preparation:
/// the same local pathname, or even a new process reusing the same AppId,
/// is not a substitute for the captured copy.
pub(super) struct PrefixNode {
    source: PathBuf,
    canonical: PathBuf,
    file: std::fs::File,
    fingerprint: (u64, u64, Option<(u64, i64, i64, i64, i64)>),
}

impl PrefixNode {
    fn fingerprint(meta: &std::fs::Metadata) -> (u64, u64, Option<(u64, i64, i64, i64, i64)>) {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.is_file().then(|| (
            meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec(),
        )))
    }

    pub(super) fn read(source: &Path, directory: bool) -> Result<Self, PrepareFailure> {
        let io = |e| PrepareFailure::from_io(&e);
        let canonical = source.canonicalize().map_err(io)?;
        let before = std::fs::metadata(&canonical).map_err(io)?;
        if if directory { !before.is_dir() } else { !before.is_file() } {
            return Err(PrepareFailure::Unavailable);
        }
        // Reject non-regular entries before opening. O_NONBLOCK also prevents
        // a substituted FIFO from stalling preparation before the fstat check.
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(&canonical).map_err(io)?;
        let actual = file.metadata().map_err(io)?;
        let fingerprint = Self::fingerprint(&actual);
        if fingerprint != Self::fingerprint(&before)
            || (if directory { !actual.is_dir() } else { !actual.is_file() }) {
            return Err(PrepareFailure::ScopeChanged);
        }
        let entry = Self { source: source.to_owned(), canonical, file, fingerprint };
        entry.check(source)?;
        Ok(entry)
    }

    pub(super) fn optional(source: &Path, dir: bool) -> Result<Option<Self>, PrepareFailure> {
        match source.symlink_metadata() {
            Ok(_) => Self::read(source, dir).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PrepareFailure::from_io(&e)),
        }
    }

    pub(super) fn check(&self, source: &Path) -> Result<(), PrepareFailure> {
        let removed_or_io = |e: std::io::Error| match PrepareFailure::from_io(&e) {
            PrepareFailure::Unavailable => PrepareFailure::ScopeChanged,
            failure => failure,
        };
        if self.source != source || source.canonicalize().map_err(removed_or_io)? != self.canonical
            || Self::fingerprint(&self.file.metadata().map_err(removed_or_io)?) != self.fingerprint
            || Self::fingerprint(&source.metadata().map_err(removed_or_io)?) != self.fingerprint {
            return Err(PrepareFailure::ScopeChanged);
        }
        Ok(())
    }

    pub(super) fn recheck(&self) -> Result<(), PrepareFailure> {
        self.check(&self.source)
    }

    pub(super) fn below(&self, root: &Self) -> bool {
        self.canonical != root.canonical && self.canonical.starts_with(&root.canonical)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct ActiveRegistration {
    user: u32,
    dll32: Option<String>,
    dll64: Option<String>,
}

fn parse_registration(text: &str, is64: Option<bool>) -> Option<ActiveRegistration> {
    if !text.starts_with("WINE REGISTRY Version 2") {
        return None;
    }
    const SECTION: &str = "Software\\\\Valve\\\\Steam\\\\ActiveProcess";
    let mut active = false;
    let mut seen = false;
    let mut user = None;
    let mut dll32 = None;
    let mut dll64 = None;
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[') {
            active = section.split_once(']').is_some_and(|(name, _)| name.eq_ignore_ascii_case(SECTION));
            if active && std::mem::replace(&mut seen, true) {
                return None;
            }
        } else if active && let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            if key.eq_ignore_ascii_case("\"ActiveUser\"") {
                let actual = u32::from_str_radix(value.strip_prefix("dword:")?, 16).ok()?;
                if user.replace(actual).is_some() { return None; }
            } else {
                let (slot, name) = if key.eq_ignore_ascii_case("\"SteamClientDll\"") {
                    (&mut dll32, "steamclient.dll")
                } else if key.eq_ignore_ascii_case("\"SteamClientDll64\"") {
                    (&mut dll64, "steamclient64.dll")
                } else {
                    continue;
                };
                let value = value.strip_prefix('"')?.strip_suffix('"')?;
                if value.len() > 4096 || value.chars().any(char::is_control) {
                    return None;
                }
                // An unrelated registry value with a similar name is not setup proof.
                if !value.rsplit(['/', '\\']).next()?.eq_ignore_ascii_case(name) {
                    return None;
                }
                if slot.replace(value.to_owned()).is_some() { return None; }
            }
        }
    }
    let user = user.filter(|u| *u != 0)?;
    let registered = match is64 {
        Some(true) => dll64.is_some(),
        Some(false) => dll32.is_some(),
        None => dll32.is_some() || dll64.is_some(),
    };
    registered.then_some(ActiveRegistration { user, dll32, dll64 })
}

pub(super) fn registration(pfx: &PrefixNode, path: &Path, is64: Option<bool>) -> Result<Option<ActiveRegistration>, PrepareFailure> {
    use std::io::Read;
    const MAX_REGISTRY_BYTES: u64 = 16 * 1024 * 1024;
    let Some(mut reg) = PrefixNode::optional(&path.join("user.reg"), false)? else { return Ok(None); };
    if !reg.below(pfx) {
        return Err(PrepareFailure::ScopeChanged);
    }
    let mut text = String::new();
    (&mut reg.file).take(MAX_REGISTRY_BYTES + 1).read_to_string(&mut text)
        .map_err(|e| PrepareFailure::from_io(&e))?;
    reg.recheck()?;
    pfx.check(path)?;
    if text.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(PrepareFailure::RegistrationUnverified);
    }
    Ok(parse_registration(&text, is64))
}

#[cfg(test)]
#[test]
fn w15_prefix_success_requires_actual_registration_and_current_entry() {
    let temp = tempfile::tempdir().unwrap();
    let pfx = temp.path().join("pfx");
    std::fs::create_dir(&pfx).unwrap();
    let pin = PrefixNode::read(&pfx, true).unwrap();
    // A helper exit of zero with a missing or unrelated registration is not Ready.
    assert!(registration(&pin, &pfx, Some(true)).unwrap().is_none());
    let correct = r#"WINE REGISTRY Version 2
[Software\\Valve\\Steam\\ActiveProcess]
"ActiveUser"=dword:00000001
"SteamClientDll64"="C:\\steamclient64.dll"
"#;
    let reg = pfx.join("user.reg");
    std::fs::write(&reg, correct.replace("steamclient64.dll", "different.dll")).unwrap();
    assert!(registration(&pin, &pfx, Some(true)).unwrap().is_none());
    std::fs::write(&reg, format!("{correct}\n\"ActiveUser\"=dword:00000000\n")).unwrap();
    assert!(registration(&pin, &pfx, Some(true)).unwrap().is_none());
    std::fs::write(&reg, correct).unwrap();
    assert!(registration(&pin, &pfx, Some(true)).unwrap().is_some());
    assert!(registration(&pin, &pfx, Some(false)).unwrap().is_none());
    std::fs::rename(&pfx, temp.path().join("old-pfx")).unwrap();
    std::fs::create_dir(&pfx).unwrap();
    std::fs::write(&reg, correct).unwrap();
    assert_eq!(pin.check(&pfx), Err(PrepareFailure::ScopeChanged));
}


pub(super) const LIBRARY: &str = "The game folder is unavailable. Check the library drive or SD card.";
const REMOVABLE_LIBRARY: &str = "The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.";
pub(super) const GAME_FILE: &str = "The game executable is missing. Verify the game files.";
pub(super) const CHOICE: &str = "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.";
pub(super) const MISSING_TOOL: &str = "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.";
const PROTON_PERMISSION: &str = "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.";
const PROTON_ACCESS: &str = "Cannot access the selected Proton launcher. Check library drive permissions or select another version in Compatibility.";
pub(super) const MISSING_GLOBAL: &str =
    "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.";
pub(super) const ROOT: &str = "The Steam library used for Proton is unavailable. Check the library folder.";
pub(super) const RUNTIME_PERMISSION: &str =
    "The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.";
pub(super) const RUNTIME: &str =
    "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.";
pub(super) const PREFIX: &str = "The Proton prefix is unavailable. Check free space and write access to the game library.";
const PREFIX_CONTENTS: &str = "The Proton prefix contains an invalid registry file or drive_c directory. Back up this game's prefix and repair it before retrying.";
const PREFIX_ACCESS: &str = "Cannot inspect the Proton prefix. Check access to this game's compatdata directory.";
pub(super) const NO_PROTON: &str = "No compatible Proton installation was found. Check the library drive and installed tools.";
const NO_BUILD: &str = "No installed game executable matches the available launch options. Check the library drive and verify the game files.";
pub(super) const NO_OPTION: &str = "no launch option for this system";
const WORKING_DIR: &str = "The game working folder is unavailable. Verify the game files.";
const STALE_PREFERENCE: &str =
    "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.";
const MISSING_MANIFEST: &str =
    "The game library manifest is missing or the library drive is unmounted. Reconnect the SD card or verify the game files.";
const OFFLINE_UNAVAILABLE: &str =
    "Network services are unavailable while offline. Ordinary local launches do not switch to official Steam.";
pub(super) const EXTERNAL_URL_ERROR: &str =
    "Could not open the requested external URL or non-DRM launch target. Check the launch target and try again.";

pub(super) fn missing_tool_message(name: &str) -> String {
    super::proton_preflight::format_missing_compat_tool(name)
}

pub(super) fn missing_global_message(name: &str) -> String {
    super::proton_preflight::format_missing_compat_tool(name)
}

pub(super) fn is_external_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("steam://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
}

pub(super) fn library(app_id: u32, dir: &Path) -> Result<(), String> {
    // App 0 is not a game. In particular, never prepare compatdata/0 for it.
    if app_id == 0 {
        return Err(NO_OPTION.into());
    }
    std::fs::read_dir(dir).map_err(|e| {
        if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
            && super::runtime_config::is_removable_library_path(dir)
        { REMOVABLE_LIBRARY } else { LIBRARY }
    })?;
    Ok(())
}

fn executable_path(install_dir: &Path, option: &LaunchOption) -> Option<std::path::PathBuf> {
    // safe_install_rel also handles directories and strips trailing "./".
    // Plan::command preserves directory suffixes, which cannot name a file.
    if matches!(option.executable.rsplit(['/', '\\']).next(), Some("" | ".")) {
        return None;
    }
    super::safe_install_rel(install_dir, &option.executable)
}

pub(super) fn installed(install_dir: &Path, option: &LaunchOption) -> bool {
    executable_path(install_dir, option).is_some_and(|p| p.is_file())
}

const GAME_ACCESS: &str = "Cannot access the game files. Check the library drive and folder permissions before trying again.";

// The library may have disappeared since plan selection. A failed stat
// alone says nothing about whether the game needs repair.
fn check_path(
    status: std::io::Result<bool>,
    missing: &'static str,
    library_present: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match status {
        Ok(true) => Ok(()),
        Ok(false) => Err(missing),
        Err(_) if !library_present() => Err(LIBRARY),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Err(missing),
        Err(_) => Err(GAME_ACCESS),
    }
}

pub(super) fn validate(option: &LaunchOption, dir: &Path) -> Result<(), String> {
    if is_external_url(&option.executable) {
        return Err(EXTERNAL_URL_ERROR.into());
    }
    let exe = executable_path(dir, option).ok_or(GAME_FILE)?;
    check_path(exe.metadata().map(|m| m.is_file()), GAME_FILE, || dir.is_dir())?;
    let cwd = &option.working_dir;
    // Steam also uses "." or ".\\" to designate the install directory.
    if cwd.starts_with(['/', '\\']) {
        return Err(WORKING_DIR.into());
    }
    if !cwd.split(['/', '\\']).all(|component| component == "." || component.is_empty()) {
        let path = super::safe_install_rel(dir, cwd).ok_or(WORKING_DIR)?;
        check_path(path.metadata().map(|m| m.is_dir()), WORKING_DIR, || dir.is_dir())?;
    }
    Ok(())
}

pub(super) fn validate_choice(choice: Option<&str>, native: bool, windows: bool) -> Result<(), String> {
    // Changing the saved platform cannot help when neither build exists.
    if !native && !windows && choice.is_some_and(|name| !name.is_empty()) {
        return Err(NO_BUILD.into());
    }
    let Some(raw) = choice.filter(|name| !name.is_empty()) else {
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || raw.chars().any(char::is_control) {
        return Err(STALE_PREFERENCE.into());
    }
    // A deliberate choice in Aurora is different from an inherited Steam
    // mapping. Only the automatic choice may follow the installed build.
    if trimmed.eq_ignore_ascii_case(super::NATIVE) {
        if !native {
            return Err(CHOICE.into());
        }
    } else if !windows {
        return Err(CHOICE.into());
    }
    Ok(())
}

/// Read-only. A disconnected SD card must not create a second prefix
/// under the game directory or write over an unavailable linked prefix.
pub(super) fn prefix(install_dir: &Path, app_id: u32) -> Result<std::path::PathBuf, String> {
    if app_id == 0 {
        return Err(NO_OPTION.into());
    }
    let private = private_play_root(app_id)?;
    prefix_for_root(install_dir, app_id, private.as_deref())
}

/// Ask the verified store scope; a failed lookup is never ordinary mode.
pub(super) fn private_play_root(app_id: u32) -> Result<Option<PathBuf>, String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let root = crate::store::qa_play_root(app_id).map_err(|e| format!("Private Play root: {e}"))?;
        if crate::store::qa_play_active() && root.is_none() {
            return Err(PRIVATE_PLAY.into());
        }
        if root.is_some() {
            check_private_inherited(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))?;
        }
        Ok(root)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = app_id; Ok(None) }
}

pub(super) const PRIVATE_PLAY: &str = "Private QA Play could not verify its isolated game paths; launch stopped.";

pub(super) fn prefix_for_root(install_dir: &Path, app_id: u32, private: Option<&Path>) -> Result<PathBuf, String> {
    if app_id == 0 { return Err(NO_OPTION.into()); }
    if let Some(root) = private {
        return private_prefix(root, app_id);
    }
    let data = local::compat::compat_data(install_dir, app_id).ok_or(PREFIX)?;
    // The outer app directory may be healthy while its actual Wine prefix
    // is a file or a dangling link to a disconnected second library.
    let pfx = data.join("pfx");
    for path in [data.parent().ok_or(PREFIX)?, data.as_path(), pfx.as_path()] {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {}
            _ => return Err(PREFIX.into()),
        }
    }
    check_existing_prefix(&pfx)?;
    Ok(data)
}

// Store owns the exclusive root and its precreated children. Never accept
// linked replacements (including a link that still has a valid target).
pub(super) fn private_entry(root: &Path, path: &Path, dir: bool, optional: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let base = std::fs::symlink_metadata(root).map_err(|_| PRIVATE_PLAY)?;
    if !base.is_dir() || !root.is_absolute() || !path.starts_with(root)
        || std::fs::canonicalize(root).ok().as_deref() != Some(root) {
        return Err(PRIVATE_PLAY.into());
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.dev() == base.dev() && m.uid() == base.uid()
            && (if dir { m.is_dir() } else { m.is_file() && m.nlink() == 1 })
            && std::fs::canonicalize(path).ok().as_deref() == Some(path) => Ok(()),
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(PRIVATE_PLAY.into()),
    }
}

fn private_prefix(root: &Path, app_id: u32) -> Result<PathBuf, String> {
    let parent = root.join("compatdata");
    let data = parent.join(app_id.to_string());
    let pfx = data.join("pfx");
    private_entry(root, &parent, true, false)?;
    for path in [&data, &pfx, &pfx.join("drive_c"), &pfx.join("drive_c/users")] {
        private_entry(root, path, true, true)?;
    }
    for name in ["user.reg", "system.reg", "userdef.reg"] {
        private_entry(root, &pfx.join(name), false, true)?;
    }
    check_existing_prefix(&pfx)?;
    Ok(data)
}

const PRIVATE_DIR_ENV: &[(&str, &str)] = &[
    ("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"),
    ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("TMPDIR", "tmp"),
    ("STEAM_COMPAT_CLIENT_INSTALL_PATH", "client-shim"),
];

pub(super) fn pin_private_env(cmd: &mut Command, root: &Path, app_id: u32, data: &Path) -> Result<(), String> {
    if data != private_prefix(root, app_id)? { return Err(PRIVATE_PLAY.into()); }
    for &(key, subdir) in PRIVATE_DIR_ENV {
        let path = root.join(subdir);
        private_entry(root, &path, true, false)?;
        cmd.env(key, path);
    }
    // Both the prefix helper and the game call this after ordinary Proton setup.
    // Only a verified private ARM64 Play reaches this point: inherited and
    // command-local switches must not opt it out of the selected tool mode.
    cmd.env("STEAM_COMPAT_DATA_PATH", data).env("PROTON_USE_ARM64", "1");
    for &key in PRIVATE_NO_REDIRECT {
        if cmd.get_envs().any(|(k, v)| k == OsStr::new(key) && v.is_some()) {
            return Err(format!("Private QA Play refuses the command's {key} override."));
        }
        cmd.env_remove(key); // suppress inheritance even after the preflight
    }
    verify_private_env(cmd, root, app_id)
}

// Wrappers copy process settings. Never spawn a command that lost a binding
// while it was being prepared. Do not modify the parent environment.
pub(super) fn verify_private_env(cmd: &Command, root: &Path, app_id: u32) -> Result<(), String> {
    let binding = |key: &str| cmd.get_envs().find(|(k, _)| *k == OsStr::new(key)).map(|(_, v)| v);
    // Missing is not proof: a wrapper that dropped a binding could inherit
    // a different value from the parent.
    if binding("PROTON_USE_ARM64") != Some(Some(OsStr::new("1")))
        || PRIVATE_NO_REDIRECT.iter().any(|key| binding(key) != Some(None)) {
        return Err(PRIVATE_PLAY.into());
    }
    let bound = |key: &str, path: &Path| binding(key) == Some(Some(path.as_os_str()));
    let data = private_prefix(root, app_id)?;
    private_entry(root, &data, true, false)?;
    if !bound("STEAM_COMPAT_DATA_PATH", &data) { return Err(PRIVATE_PLAY.into()); }
    for &(key, subdir) in PRIVATE_DIR_ENV {
        let path = root.join(subdir);
        private_entry(root, &path, true, false)?;
        if !bound(key, &path) { return Err(PRIVATE_PLAY.into()); }
    }
    Ok(())
}

// This opt-in path supports the unmodified installed-game command only.
// Refuse arbitrary game arguments as well as env overrides and wrappers;
// do not parse or loosen the normal wrapper policy.
pub(super) fn private_options(raw: &str, opts: &super::UserOptions, has_connect: bool) -> Result<(), String> {
    if !matches!(raw.trim(), "" | "%command%") || has_connect || !opts.wrapper.is_empty()
        || !opts.env.is_empty() || !opts.args.is_empty() {
        return Err("Private QA Play does not accept custom launch options, plugin wrappers or remote arguments.".into());
    }
    Ok(())
}

// None of these redirects is required by the private command. Unlike ordinary
// Play, refuse external mounts, Wine/FEX providers and Proton/client/Vela sinks.
const PRIVATE_NO_REDIRECT: &[&str] = &[
    "PRESSURE_VESSEL_FILESYSTEMS_RW", "STEAM_COMPAT_MOUNTS", "WINEPREFIX",
    "WINELOADER", "WINESERVER", "WINEDLLPATH", "WINEARCH", "FEX_APP_CONFIG",
    "FEX_APP_CONFIG_LOCATION", "PROTON_LOG_DIR", "STEAMINRUST_STEAMCLIENT_LOG",
    "VELA_NPUSR_LIVE_FILE", "VELA_NPUSR_LOG_FILE", "LD_AUDIT",
];

fn check_private_inherited(is_set: impl Fn(&str) -> bool) -> Result<(), String> {
    // Unlike the redirects above, these may have legitimate command-local
    // bindings derived from the selected runtime or the verified overlay.
    for key in PRIVATE_NO_REDIRECT.iter().copied().chain(["STEAM_COMPAT_TOOL_PATHS",
        "STEAM_COMPAT_LIBRARY_PATHS", "PRESSURE_VESSEL_FILESYSTEMS_RO",
        "VK_ADD_IMPLICIT_LAYER_PATH", "LD_PRELOAD"]) {
        if is_set(key) { return Err(format!("Private QA Play refuses the inherited {key} override.")); }
    }
    Ok(())
}

// A new prefix may have none of these entries. Reject only positive evidence
// of damage, never create/repair/delete a registry or a player's save here.
fn check_existing_prefix(pfx: &Path) -> Result<(), &'static str> {
    for (name, directory) in [("drive_c", true), ("system.reg", false), ("user.reg", false)] {
        let path = pfx.join(name);
        match std::fs::metadata(&path) {
            Ok(m) if (directory && m.is_dir()) || (!directory && m.is_file() && m.len() > 0) => {}
            Ok(_) => return Err(PREFIX_CONTENTS),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => return Err(PREFIX_CONTENTS),
                Err(_) => return Err(PREFIX_ACCESS),
            },
            Err(_) => return Err(PREFIX_ACCESS),
        }
    }
    Ok(())
}

pub(super) fn tool(
    local: Option<&str>,
    global: Option<&str>,
    lookup: impl FnOnce(&str) -> Option<local::compat::CompatTool>,
    automatic: impl FnOnce() -> Option<local::compat::CompatTool>,
) -> Result<local::compat::CompatTool, String> {
    let selected = if let Some(raw) = local {
        let name = raw.trim();
        if name.is_empty() || name.len() > 256 || raw.chars().any(char::is_control) {
            return Err(MISSING_TOOL.into());
        }
        lookup(name).ok_or_else(|| missing_tool_message(name))?
    } else if let Some(raw) = global {
        let name = raw.trim();
        if name.is_empty() || name.len() > 256 || raw.chars().any(char::is_control) {
            return Err(MISSING_GLOBAL.into());
        }
        lookup(name).ok_or_else(|| missing_global_message(name))?
    } else {
        automatic().ok_or(NO_PROTON)?
    };
    // Only a direct tool is exec'd by the launcher. A runtime has its
    // own entry point and is checked by runtime_for instead.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if selected.runtime_app.unwrap_or(0) == 0 {
        check_tool_script(&selected.script(), true)?;
    }
    Ok(selected)
}

pub(super) fn check_tool_script(script: &Path, direct: bool) -> Result<(), &'static str> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(script)
        .map(|m| m.is_file().then(|| m.permissions().mode()));
    if direct {
        direct_script(mode)?;
        #[cfg(target_os = "linux")]
        executable_for_user(script).map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => PROTON_PERMISSION,
            kind => tool_lookup_error(kind),
        })?;
        Ok(())
    } else {
        match mode {
            Err(e) => Err(tool_lookup_error(e.kind())),
            Ok(None) => Err(MISSING_TOOL),
            Ok(Some(_)) => Ok(()),
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn executable_for_user(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // A visible execute bit alone cannot detect an ACL or a noexec mount.
    let rc = unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

// A stale or unreadable mount is not proof the tool has been uninstalled.
// Keep metadata failures distinct from a missing entry and an unexecutable one.
fn tool_lookup_error(kind: std::io::ErrorKind) -> &'static str {
    match kind {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => MISSING_TOOL,
        _ => PROTON_ACCESS,
    }
}

fn direct_script(mode: std::io::Result<Option<u32>>) -> Result<(), &'static str> {
    match mode {
        Err(e) => Err(tool_lookup_error(e.kind())),
        Ok(None) => Err(MISSING_TOOL),
        Ok(Some(bits)) if bits & 0o111 == 0 => Err(PROTON_PERMISSION),
        Ok(Some(_)) => Ok(()),
    }
}

/// Host Wine redirection variables that must not leak from a parent shell into
/// a Proton launch (they can corrupt the prefix or spawn a mismatched host
/// `wineserver`). Explicit player Launch Options are applied later via
/// `UserOptions::wrap` and continue to win.
const STALE_WINE_ENV: &[&str] = &[
    "WINEPREFIX",
    "WINESERVER",
    "WINELOADER",
    "WINEDLLPATH",
    "WINEARCH",
];

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !out.iter().any(|existing| existing == &path) {
        out.push(path);
    }
}

// Collect only reason codes and counts. Never format a rejected path, env
// value, symlink destination or I/O error into a warning.
#[cfg(target_os = "linux")]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum PvReject {
    ControlCharacter,
    InvalidSyntax,
    RemovableLibraryUnavailable,
    DirectoryMissing,
    SymlinkOrDanglingLink,
    NotDirectory,
    AccessUnavailable,
    ReservedRoot,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct PvReview {
    seen: std::collections::HashSet<PathBuf>,
    dirs: Vec<PathBuf>,
    rejected: std::collections::BTreeMap<PvReject, usize>,
}

#[cfg(target_os = "linux")]
impl PvReview {
    fn note(&mut self, reason: PvReject) {
        *self.rejected.entry(reason).or_default() += 1;
    }

    fn add(&mut self, path: &Path) {
        if self.seen.contains(path) { return; }
        match verified_pv_directory(path) {
            Ok(dir) if self.seen.insert(dir.clone()) => self.dirs.push(dir),
            Ok(_) => {}
            Err(reason) => self.note(reason),
        }
    }

    fn add_list(&mut self, value: &OsStr) {
        let Some(raw) = value.to_str() else {
            self.note(PvReject::InvalidSyntax);
            return;
        };
        // Never salvage a suffix following an escaped delimiter or newline.
        if raw.chars().any(char::is_control) {
            self.note(PvReject::ControlCharacter);
        } else if raw.contains('\\') {
            self.note(PvReject::InvalidSyntax);
        } else {
            for entry in raw.split(':') {
                self.add(Path::new(entry));
            }
        }
    }

    fn finish(mut self, source: &'static str) -> Option<OsString> {
        let joined = if self.dirs.is_empty() { None } else {
            match std::env::join_paths(&self.dirs) {
                Ok(list) => Some(list),
                Err(_) => { self.note(PvReject::InvalidSyntax); None }
            }
        };
        for (reason, count) in &self.rejected {
            tracing::warn!(source, ?reason, count = *count, "skipped unverified runtime directories");
        }
        joined
    }
}

#[cfg(target_os = "linux")]
fn unavailable_pv_directory(path: &Path, err: std::io::ErrorKind) -> PvReject {
    match err {
        std::io::ErrorKind::NotFound if super::runtime_config::is_removable_library_path(path) =>
            PvReject::RemovableLibraryUnavailable,
        std::io::ErrorKind::NotFound => PvReject::DirectoryMissing,
        std::io::ErrorKind::NotADirectory => PvReject::NotDirectory,
        _ => PvReject::AccessUnavailable,
    }
}

#[cfg(target_os = "linux")]
fn verified_pv_directory(path: &Path) -> Result<PathBuf, PvReject> {
    let value = path.to_str().ok_or(PvReject::InvalidSyntax)?;
    if value.chars().any(char::is_control) {
        return Err(PvReject::ControlCharacter);
    }
    if !path.is_absolute() || value.contains([':', '\\'])
        || path.components().any(|c| c == std::path::Component::ParentDir)
    {
        return Err(PvReject::InvalidSyntax);
    }
    if path.parent().is_none() || path == Path::new("/usr") {
        return Err(PvReject::ReservedRoot);
    }
    // Inspect parents first. A dangling alias (including a parent alias)
    // is not evidence that the SD card is offline. Never read its target.
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        let meta = std::fs::symlink_metadata(&prefix)
            .map_err(|e| unavailable_pv_directory(path, e.kind()))?;
        if meta.file_type().is_symlink() { return Err(PvReject::SymlinkOrDanglingLink); }
        if !meta.is_dir() { return Err(PvReject::NotDirectory); }
    }
    let canonical = std::fs::canonicalize(path).map_err(|e| unavailable_pv_directory(path, e.kind()))?;
    if canonical != path { return Err(PvReject::SymlinkOrDanglingLink); }
    if !std::fs::metadata(&canonical)
        .map_err(|e| unavailable_pv_directory(path, e.kind()))?.is_dir() {
        return Err(PvReject::NotDirectory);
    }
    Ok(canonical)
}

#[cfg(target_os = "linux")]
fn verified_pv_list(value: &OsStr) -> PvReview {
    let mut review = PvReview::default();
    review.add_list(value);
    review
}

/// A command-local override (including removal) wins over the inherited
/// list. No host environment, RW mounts or loader flags are changed.
#[cfg(target_os = "linux")]
fn filter_pv_env(cmd: &mut Command, key: &'static str, inherited: Option<&OsStr>) {
    let current = cmd.get_envs().find(|(name, _)| *name == OsStr::new(key))
        .map_or(inherited, |(_, value)| value);
    let Some(value) = current else { return };
    match verified_pv_list(value).finish(key) {
        Some(clean) if clean.as_os_str() == value => {}
        Some(clean) => { cmd.env(key, clean); }
        None => { cmd.env_remove(key); }
    }
}

fn library_root_of(dir: &Path) -> Option<PathBuf> {
    if dir.parent().and_then(|p| p.file_name()) == Some(OsStr::new("common")) {
        dir.parent().and_then(Path::parent).map(Path::to_path_buf)
    } else {
        None
    }
}

/// Colon-separated `STEAM_COMPAT_TOOL_PATHS` exposing the compatibility tool
/// folder and Steam Linux Runtime folder (e.g. `SteamLinuxRuntime_4-arm64`) to
/// pressure-vessel, preserving any inherited entries.
pub(super) fn compat_tool_paths(
    tool_dir: &Path,
    runtime_entry: Option<&Path>,
    inherited: Option<&OsStr>,
) -> Option<OsString> {
    let mut paths = Vec::new();
    push_unique_path(&mut paths, tool_dir.to_path_buf());
    if let Some(runtime_dir) = runtime_entry.and_then(Path::parent) {
        push_unique_path(&mut paths, runtime_dir.to_path_buf());
    }
    if let Some(existing) = inherited {
        for path in std::env::split_paths(existing) {
            push_unique_path(&mut paths, path);
        }
    }
    if paths.is_empty() {
        None
    } else {
        std::env::join_paths(&paths).ok()
    }
}

/// Colon-separated `STEAM_COMPAT_LIBRARY_PATHS` covering both the game's
/// library (e.g. SD card) and the Steam/tool/runtime library (e.g. internal
/// storage), preserving any inherited entries without duplicates.
pub(super) fn compat_library_paths(
    game_library: Option<&Path>,
    steam_root: &Path,
    tool_dir: &Path,
    runtime_entry: Option<&Path>,
    inherited: Option<&OsStr>,
) -> Option<OsString> {
    let mut paths = Vec::new();
    if let Some(lib) = game_library {
        push_unique_path(&mut paths, lib.to_path_buf());
    }
    if !steam_root.as_os_str().is_empty() {
        push_unique_path(&mut paths, steam_root.join("steamapps"));
    }
    if let Some(lib) = library_root_of(tool_dir) {
        push_unique_path(&mut paths, lib);
    }
    if let Some(lib) = runtime_entry.and_then(Path::parent).and_then(library_root_of) {
        push_unique_path(&mut paths, lib);
    }
    #[cfg(target_os = "linux")]
    {
        let mut review = PvReview::default();
        for path in &paths { review.add(path); }
        if let Some(existing) = inherited { review.add_list(existing); }
        review.finish("STEAM_COMPAT_LIBRARY_PATHS")
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(existing) = inherited {
            for path in std::env::split_paths(existing) { push_unique_path(&mut paths, path); }
        }
        if paths.is_empty() { None } else { std::env::join_paths(&paths).ok() }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configure_proton_env_with(
    cmd: &mut Command,
    tool: &local::compat::CompatTool,
    runtime_entry: Option<&Path>,
    steam_root: &Path,
    data: &Path,
    install_dir: &Path,
    game_library: Option<&Path>,
    app_id: model::AppId,
    inherited_tool_paths: Option<&OsStr>,
    inherited_library_paths: Option<&OsStr>,
    inherited_proton_arm64: Option<&OsStr>,
) {
    // Clear stale host Wine redirections while preserving FEX_*, PROTON_*,
    // WINEDLLOVERRIDES, DXVK_*, VKD3D_*, TU_DEBUG, and any Launch Options.
    for &key in STALE_WINE_ENV {
        cmd.env_remove(key);
    }
    cmd.env("STEAM_COMPAT_DATA_PATH", data)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam_root)
        .env("STEAM_COMPAT_INSTALL_PATH", install_dir)
        .env("STEAM_COMPAT_APP_ID", app_id.to_string());
    if let Some(libs) = compat_library_paths(
        game_library,
        steam_root,
        &tool.dir,
        runtime_entry,
        inherited_library_paths,
    ) {
        cmd.env("STEAM_COMPAT_LIBRARY_PATHS", libs);
    } else {
        // Do not inherit or reinstall a list we just rejected.
        cmd.env_remove("STEAM_COMPAT_LIBRARY_PATHS");
    }
    if let Some(tools) = compat_tool_paths(&tool.dir, runtime_entry, inherited_tool_paths) {
        cmd.env("STEAM_COMPAT_TOOL_PATHS", tools);
    }
    // Proton ARM64 (FEX / ARM64EC) honors PROTON_USE_ARM64=1. Set it only when
    // unset in the inherited environment so explicit session/user settings win.
    if tool.is_arm64() && inherited_proton_arm64.is_none()
        && !cmd.get_envs().any(|(key, _)| key == OsStr::new("PROTON_USE_ARM64"))
    {
        cmd.env("PROTON_USE_ARM64", "1");
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configure_proton_env(
    cmd: &mut Command,
    tool: &local::compat::CompatTool,
    runtime_entry: Option<&Path>,
    steam_root: &Path,
    data: &Path,
    install_dir: &Path,
    game_library: Option<&Path>,
    app_id: model::AppId,
) {
    // All callers pass a fresh inheriting proton_base command. This is a
    // subset-only filter on already configured read-only/search directories.
    #[cfg(target_os = "linux")]
    for key in ["PRESSURE_VESSEL_FILESYSTEMS_RO", "VK_ADD_IMPLICIT_LAYER_PATH"] {
        filter_pv_env(cmd, key, std::env::var_os(key).as_deref());
    }
    let inherited_tools = std::env::var_os("STEAM_COMPAT_TOOL_PATHS");
    let inherited_libs = std::env::var_os("STEAM_COMPAT_LIBRARY_PATHS");
    let inherited_arm64 = std::env::var_os("PROTON_USE_ARM64");
    configure_proton_env_with(
        cmd,
        tool,
        runtime_entry,
        steam_root,
        data,
        install_dir,
        game_library,
        app_id,
        inherited_tools.as_deref(),
        inherited_libs.as_deref(),
        inherited_arm64.as_deref(),
    );
}

/// On Odin standalone Wayland (outside Gamescope), an inherited
/// `ENABLE_GAMESCOPE_WSI=1` breaks Proton Vulkan swapchains (e.g. TUNIC).
/// Scrub it and default `DISABLE_GAMESCOPE_WSI=1` unless already set explicitly.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn scrub_non_gamescope_wsi(
    cmd: &mut Command,
    wayland_display: Option<&OsStr>,
    gamescope_display: Option<&OsStr>,
    inherited_disable_wsi: Option<&OsStr>,
) {
    // The child's selected display wins even when it explicitly unsets an inherited marker.
    let visible = |key: &str, inherited: Option<&OsStr>| {
        cmd.get_envs().find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, value)| value.is_some_and(|v| !v.is_empty()))
            .unwrap_or_else(|| inherited.is_some_and(|v| !v.is_empty()))
    };
    let wayland = visible("WAYLAND_DISPLAY", wayland_display);
    let gamescope = visible("GAMESCOPE_WAYLAND_DISPLAY", gamescope_display);
    if !wayland || gamescope {
        return;
    }
    let explicit = cmd.get_envs().any(|(name, _)| {
        name == OsStr::new("ENABLE_GAMESCOPE_WSI") || name == OsStr::new("DISABLE_GAMESCOPE_WSI")
    });
    if explicit {
        return;
    }
    cmd.env_remove("ENABLE_GAMESCOPE_WSI");
    if inherited_disable_wsi.is_none() {
        cmd.env("DISABLE_GAMESCOPE_WSI", "1");
    }
}

// A same-named but stale manifest is not evidence that this copy is
// installed. Do not follow a link or read unbounded data from removed media.
fn manifest_matches_launch(path: &Path, app_id: u32, folder: &OsStr) -> bool {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const MAX_ACF: u64 = 4 * 1024 * 1024;
    let Some(folder) = folder.to_str() else { return false };
    let Ok(file) = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) else { return false };
    if !file.metadata().is_ok_and(|m| m.is_file() && (1..=MAX_ACF).contains(&m.len())) {
        return false;
    }
    let mut text = String::new();
    if !file.take(MAX_ACF + 1).read_to_string(&mut text).is_ok_and(|n| n <= MAX_ACF as usize) {
        return false;
    }
    local::manage::matches_selected_install(&text, app_id, folder)
}

/// Read-only `G02a` library and SD-card manifest preflight.
/// Never creates directories, never falls back across drives, and never escalates to Steam.
pub(super) fn check_library_preflight(
    app_id: u32,
    install_dir: &Path,
    require_manifest: bool,
) -> Result<(), super::runtime_config::LaunchFailureDiagnostic> {
    use super::runtime_config::{LaunchFailureDiagnostic, OrdinaryLaunchFault, is_removable_library_path};
    if let Err(err) = library(app_id, install_dir) {
        if app_id == 0 {
            return Err(LaunchFailureDiagnostic::ordinary(
                OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
                err,
                "Select a valid installed game before launching.",
            ));
        }
        let recovery = if is_removable_library_path(install_dir) {
            "Remount the SD card or removable drive and retry. Aurora will not fall back to another library copy or official Steam."
        } else {
            "Reconnect the library drive or SD card and check folder permissions."
        };
        return Err(LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::UnmountedLibraryOrManifest,
            err,
            recovery,
        ));
    }
    if require_manifest {
        let manifest = library_root_of(install_dir)
            .map(|apps| apps.join(format!("appmanifest_{app_id}.acf")));
        let valid = manifest.as_deref().zip(install_dir.file_name())
            .is_some_and(|(path, folder)| manifest_matches_launch(path, app_id, folder));
        if !valid {
            return Err(LaunchFailureDiagnostic::ordinary(
                OrdinaryLaunchFault::UnmountedLibraryOrManifest,
                MISSING_MANIFEST,
                "Reconnect the library drive or verify the game files in Aurora. Do not switch to another drive copy.",
            ));
        }
    }
    Ok(())
}

/// Map an `odin_launch` or ordinary local launch error into an actionable `G02a` diagnostic.
/// Guarantees `should_request_steam_handoff == false`, `may_start_steam_or_host == false`,
/// and `mutates_steam_vdf == false`.
pub(super) fn diagnose_launch_error(error: &str) -> super::runtime_config::LaunchFailureDiagnostic {
    use super::runtime_config::{LaunchFailureDiagnostic, OrdinaryLaunchFault};
    // Shortcut targets and working directories may contain a private path.
    // Name the editable field, not that path. Preserve original quoting in the shortcut.
    let kind = error.split_once(':').map_or(error, |(tag, _)| tag).trim();
    if kind.eq_ignore_ascii_case("program file unavailable") || kind.eq_ignore_ascii_case("working directory not found") {
        let recovery = if kind.eq_ignore_ascii_case("program file unavailable") {
            i18n::t!("Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library.")
        } else {
            i18n::t!("Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library.")
        };
        return LaunchFailureDiagnostic::ordinary(OrdinaryLaunchFault::MissingExecutable, recovery, "");
    }
    match error {
        LIBRARY | REMOVABLE_LIBRARY | MISSING_MANIFEST => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::UnmountedLibraryOrManifest,
            error,
            "Reconnect the SD card or library drive and verify the game files.",
        ),
        MISSING_TOOL | PROTON_PERMISSION | PROTON_ACCESS | MISSING_GLOBAL | ROOT | RUNTIME
        | RUNTIME_PERMISSION | NO_PROTON => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::MissingCompatTool,
            error,
            "Reconnect the library drive containing the compatibility tool or choose an installed Proton version in Compatibility.",
        ),
        PREFIX_CONTENTS | PREFIX_ACCESS => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::UnavailablePrefix, error, "",
        ),
        PREFIX => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::UnavailablePrefix,
            error,
            "Check free space, write permissions, and library mount health before retrying.",
        ),
        GAME_FILE | WORKING_DIR | NO_BUILD | NO_OPTION | GAME_ACCESS => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::MissingExecutable,
            error,
            "Verify the game files and check library drive permissions.",
        ),
        CHOICE | STALE_PREFERENCE => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            error,
            "Open Compatibility and choose a valid installed platform or Proton version.",
        ),
        OFFLINE_UNAVAILABLE => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::OfflineUnavailable,
            error,
            "Reconnect to the network or continue launching installed local files offline.",
        ),
        EXTERNAL_URL_ERROR => LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::ExternalUrlOrNonDrmError,
            error,
            "Check the external URL or non-DRM launch target and try again.",
        ),
        _ if error.starts_with(super::proton_preflight::MISSING_COMPAT_TOOL_PREFIX)
            && super::proton_preflight::missing_compat_tool_name(error).is_none() =>
        {
            LaunchFailureDiagnostic::ordinary(
                OrdinaryLaunchFault::MissingCompatTool, MISSING_TOOL,
                "Return to Compatibility and choose an installed tool.",
            )
        }
        _ if error.starts_with("The selected Proton version '")
            || error.starts_with("The Proton version '")
            || error.starts_with("Selected compatibility tool '")
            || error.starts_with("Saved compatibility tool ") =>
        {
            LaunchFailureDiagnostic::ordinary(
                OrdinaryLaunchFault::MissingCompatTool,
                error,
                "Reconnect the library drive containing the compatibility tool or choose an installed Proton version in Compatibility.",
            )
        }
        _ => super::runtime_config::classify_launch_error_core(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn private_test_root() -> (tempfile::TempDir, PathBuf) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(fixture.path()).unwrap().join("private");
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("compatdata")).unwrap();
        for &(_, dir) in PRIVATE_DIR_ENV { fs::create_dir(root.join(dir)).unwrap(); }
        (fixture, root)
    }

    #[test]
    fn private_prefix_probe_never_falls_back_to_an_existing_library_prefix() {
        let (fixture, root) = private_test_root();
        let library = fixture.path().join("steamapps");
        let game = library.join("common/OwnedGame");
        let real = library.join("compatdata/42");
        fs::create_dir_all(real.join("pfx")).unwrap();
        fs::write(real.join("pfx/user.reg"), b"real registry").unwrap();
        assert_eq!(prefix_for_root(&game, 42, None).unwrap(), real);
        assert_eq!(prefix_for_root(&game, 42, Some(&root)).unwrap(), root.join("compatdata/42"));
        assert!(!root.join("compatdata/42").exists()); // probe only
        assert!(prefix_for_root(&game, 42, Some(&root.join("absent"))).is_err());
        std::os::unix::fs::symlink(&real, root.join("compatdata/42")).unwrap();
        assert!(prefix_for_root(&game, 42, Some(&root)).is_err());
        assert_eq!(fs::read(real.join("pfx/user.reg")).unwrap(), b"real registry");
    }

    #[test]
    fn private_registry_hardlinks_are_refused() {
        let (fixture, root) = private_test_root();
        let real = fixture.path().join("existing-user.reg");
        fs::write(&real, b"shared registry").unwrap();
        let pfx = root.join("compatdata/7/pfx");
        fs::create_dir_all(&pfx).unwrap();
        fs::hard_link(&real, pfx.join("user.reg")).unwrap();
        assert!(private_prefix(&root, 7).is_err());
        assert_eq!(fs::read(real).unwrap(), b"shared registry");
    }

    #[test]
    fn private_helper_and_game_env_are_child_only_and_rechecked_after_wrap() {
        let (_fixture, root) = private_test_root();
        let data = root.join("compatdata/7");
        fs::create_dir(&data).unwrap();
        let mut cmd = Command::new("fixture-never-spawn");
        pin_private_env(&mut cmd, &root, 7, &data).unwrap();
        for &(key, dir) in PRIVATE_DIR_ENV {
            assert!(cmd.get_envs().any(|(k, v)| k == OsStr::new(key) && v == Some(root.join(dir).as_os_str())));
        }
        assert!(verify_private_env(&cmd, &root, 8).is_err());
        cmd.env("STEAM_COMPAT_CLIENT_INSTALL_PATH", "/elsewhere");
        assert!(verify_private_env(&cmd, &root, 7).is_err());
        assert!(pin_private_env(&mut cmd, &root, 7, &root.join("compatdata/8")).is_err());
    }

    #[test]
    fn private_proton_pins_arm_mode_after_normal_inheritance_and_rechecks_wrappers() {
        let (_fixture, root) = private_test_root();
        let data = root.join("compatdata/7");
        fs::create_dir(&data).unwrap();
        let tool = local::compat::CompatTool {
            app_id: Some(4_628_740), name: "proton_11-arm64".into(),
            display: "Proton 11.0 (ARM64)".into(), dir: root.join("tool"), runtime_app: Some(4_185_400),
        };
        let arm = OsStr::new("PROTON_USE_ARM64");
        for prior in ["0", "2", "", "1"] {
            let mut cmd = Command::new("fixture-never-spawn");
            configure_proton_env_with(&mut cmd, &tool, None, &root, &data, &root, None, 7,
                None, None, Some(OsStr::new(prior)));
            assert!(cmd.get_envs().all(|(key, _)| key != arm)); // ordinary Play still inherits
            pin_private_env(&mut cmd, &root, 7, &data).unwrap();
            assert!(cmd.get_envs().any(|(k, v)| k == arm && v == Some(OsStr::new("1"))));
            for changed in ["0", "2", ""] {
                cmd.env(arm, changed);
                assert!(verify_private_env(&cmd, &root, 7).is_err());
            }
            pin_private_env(&mut cmd, &root, 7, &data).unwrap(); // also replaces command-local values
            cmd.env_remove(arm);
            assert!(verify_private_env(&cmd, &root, 7).is_err());
        }
        for key in ["PROTON_LOG_DIR", "STEAMINRUST_STEAMCLIENT_LOG", "PRESSURE_VESSEL_FILESYSTEMS_RW",
            "VELA_NPUSR_LIVE_FILE", "VELA_NPUSR_LOG_FILE", "FEX_APP_CONFIG"] {
            let mut cmd = Command::new("fixture-never-spawn");
            pin_private_env(&mut cmd, &root, 7, &data).unwrap();
            cmd.env(key, "/unreviewed");
            assert!(verify_private_env(&cmd, &root, 7).is_err());
            assert!(pin_private_env(&mut cmd, &root, 7, &data).is_err());
        }
    }

    #[test]
    fn private_play_rejects_custom_options_and_unreviewed_inherited_overrides() {
        let ordinary = super::super::UserOptions::parse("HOME=/redirect %command%");
        assert!(private_options("", &ordinary, false).is_err());
        for raw in ["wrapper %command%", "--arbitrary", "WINEPREFIX=/outside %command%", "env -u HOME %command%"] {
            assert!(private_options(raw, &super::super::UserOptions::parse(raw), false).is_err());
        }
        let empty = super::super::UserOptions::default();
        assert!(private_options("", &empty, true).is_err());
        assert!(private_options("%command%", &empty, false).is_ok());
        for key in ["PRESSURE_VESSEL_FILESYSTEMS_RW", "PRESSURE_VESSEL_FILESYSTEMS_RO",
            "VK_ADD_IMPLICIT_LAYER_PATH", "LD_PRELOAD", "FEX_APP_CONFIG_LOCATION", "VELA_NPUSR_LOG_FILE"] {
            assert!(check_private_inherited(|k| k == key).is_err());
        }
        assert!(check_private_inherited(|k| k == "PROTON_USE_ARM64").is_ok()); // the child pins it
        assert!(check_private_inherited(|_| false).is_ok());
    }

    #[test]
    fn metadata_errors_do_not_recommend_reinstalling_an_unreadable_tool() {
        use std::io::ErrorKind;
        for kind in [ErrorKind::PermissionDenied, ErrorKind::Other, ErrorKind::TimedOut] {
            assert_eq!(direct_script(Err(kind.into())), Err(PROTON_ACCESS));
        }
        assert_eq!(direct_script(Err(ErrorKind::NotFound.into())), Err(MISSING_TOOL));
        assert_eq!(direct_script(Ok(Some(0o600))), Err(PROTON_PERMISSION));
    }

    fn native(executable: &str, working_dir: &str) -> LaunchOption {
        LaunchOption {
            executable: executable.into(),
            os_list: "linux".into(),
            working_dir: working_dir.into(),
            ..Default::default()
        }
    }

    #[test]
    fn launch_host_policy_missing_sd_folder_file_or_workdir_stops_before_launch() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("steamapps/common/Arcade");
        assert_eq!(library(7, &dir).unwrap_err(), LIBRARY);
        assert!(!dir.exists());
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(library(0, &dir).unwrap_err(), NO_OPTION);
        assert_eq!(validate(&native("Arcade", ""), &dir).unwrap_err(), GAME_FILE);
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("Arcade"), []).unwrap();
        for cwd in ["", ".", ".\\", "./", "assets", ".\\assets"] {
            validate(&native("Arcade", cwd), &dir).unwrap();
        }
        for cwd in ["missing", "../Arcade", "/", "\\", "Arcade"] {
            assert_eq!(validate(&native("Arcade", cwd), &dir).unwrap_err(), WORKING_DIR);
        }
        for exe in ["Arcade/", "Arcade/.", "Arcade\\.", "assets", "../Arcade/Arcade", "/usr/bin/true", "\\Arcade"] {
            assert_eq!(validate(&native(exe, ""), &dir).unwrap_err(), GAME_FILE);
        }
        assert!(!base.path().join("steamapps/compatdata").exists());
    }

    #[test]
    fn wave9_shortcut_diagnostic_never_echoes_a_broken_private_target_or_starts_steam() {
        for error in ["program file unavailable: /private/one two", "working directory not found: /private/three"] {
            let d = diagnose_launch_error(error);
            assert_eq!(d.fault, super::super::runtime_config::OrdinaryLaunchFault::MissingExecutable);
            assert!(!d.message.is_empty() && !d.message.contains("/private/"));
            assert!(!d.may_start_steam_or_host && !d.should_request_steam_handoff && !d.mutates_steam_vdf);
        }
    }

    #[test]
    fn check_path_distinguishes_detached_storage_from_local_failure() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        for missing in [GAME_FILE, WORKING_DIR] {
            assert_eq!(check_path(Err(NotFound.into()), missing, || false), Err(LIBRARY));
            assert_eq!(check_path(Err(NotFound.into()), missing, || true), Err(missing));
            assert_eq!(check_path(Err(PermissionDenied.into()), missing, || true), Err(GAME_ACCESS));
            assert_eq!(check_path(Ok(false), missing, || true), Err(missing));
            assert_eq!(check_path(Ok(true), missing, || panic!("no redundant library check")), Ok(()));
        }
    }

    #[test]
    fn proton_prefix_checks_the_inner_directory_without_creating_it() {
        let library = tempfile::tempdir().unwrap();
        let game = library.path().join("外置 游戏库/steamapps/common/测试 游戏");
        fs::create_dir_all(&game).unwrap();
        let data = prefix(&game, 42).unwrap();
        let pfx = data.join("pfx");
        assert!(!data.exists());
        fs::create_dir_all(&data).unwrap();
        assert_eq!(prefix(&game, 42).unwrap(), data);
        assert!(!pfx.exists());
        fs::write(&pfx, b"keep").unwrap();
        assert_eq!(prefix(&game, 42).unwrap_err(), PREFIX);
        assert_eq!(fs::read(&pfx).unwrap(), b"keep");
    }

    #[test]
    fn wave5_initialized_prefix_damage_is_read_only_and_missing_parts_are_allowed() {
        let tmp = tempfile::tempdir().unwrap();
        let pfx = tmp.path();
        assert!(check_existing_prefix(pfx).is_ok());
        fs::create_dir(pfx.join("drive_c")).unwrap();
        fs::write(pfx.join("system.reg"), b"WINE REGISTRY Version 2").unwrap();
        assert!(check_existing_prefix(pfx).is_ok());
        fs::write(pfx.join("user.reg"), b"").unwrap();
        assert_eq!(check_existing_prefix(pfx), Err(PREFIX_CONTENTS));
        assert_eq!(fs::read(pfx.join("user.reg")).unwrap(), b"");
        fs::remove_file(pfx.join("user.reg")).unwrap();
        std::os::unix::fs::symlink(pfx.join("absent"), pfx.join("user.reg")).unwrap();
        assert_eq!(check_existing_prefix(pfx), Err(PREFIX_CONTENTS));
        assert!(!diagnose_launch_error(PREFIX_CONTENTS).may_start_steam_or_host);
    }

    #[test]
    fn direct_proton_distinguishes_missing_and_non_executable() {
        assert_eq!(direct_script(Ok(None)), Err(MISSING_TOOL));
        assert_eq!(direct_script(Ok(Some(0o644))), Err(PROTON_PERMISSION));
        assert_eq!(direct_script(Ok(Some(0o755))), Ok(()));
    }

    #[test]
    fn inaccessible_proton_is_not_reported_as_removed() {
        use std::io::ErrorKind;
        assert_eq!(direct_script(Err(ErrorKind::PermissionDenied.into())), Err(PROTON_ACCESS));
        assert_eq!(direct_script(Err(ErrorKind::NotFound.into())), Err(MISSING_TOOL));
    }

    #[test]
    fn no_installed_build_is_not_a_bad_platform_preference() {
        for choice in [super::super::NATIVE, super::super::DEFAULT_PROTON, "Custom Proton"] {
            assert_eq!(validate_choice(Some(choice), false, false).unwrap_err(), NO_BUILD);
        }
        assert_eq!(validate_choice(Some("Custom Proton"), true, false).unwrap_err(), CHOICE);
        assert_eq!(validate_choice(Some(super::super::NATIVE), false, true).unwrap_err(), CHOICE);
        assert_eq!(validate_choice(None, false, false), Ok(()));
    }

    #[test]
    fn launch_host_policy_explicit_compatibility_is_not_a_fallback() {
        use super::super::{DEFAULT_PROTON, NATIVE};
        assert_eq!(validate_choice(Some(NATIVE), false, true).unwrap_err(), CHOICE);
        for windows in [DEFAULT_PROTON, "Player-ARM64"] {
            assert_eq!(validate_choice(Some(windows), true, false).unwrap_err(), CHOICE);
            validate_choice(Some(windows), true, true).unwrap();
        }
        validate_choice(None, true, false).unwrap();
        validate_choice(None, false, true).unwrap();

        let tool_lookup = |name: &str| {
            (name == "Installed").then(|| local::compat::CompatTool {
                name: name.to_string(),
                display: name.to_string(),
                app_id: None,
                runtime_app: Some(1), // Selection fixture, no direct host script.
                dir: "custom".into(),
            })
        };
        assert_eq!(
            tool(Some("Removed"), Some("Installed"), tool_lookup, || panic!("fell back")).unwrap_err(),
            missing_tool_message("Removed")
        );
        assert_eq!(
            tool(None, Some("Removed"), tool_lookup, || panic!("fell back")).unwrap_err(),
            missing_global_message("Removed")
        );
        assert_eq!(
            tool(Some("Installed"), Some("Removed"), tool_lookup, || None).unwrap().name,
            "Installed"
        );
        assert_eq!(
            tool(None, None, |_| panic!("looked up a pin"), || tool_lookup("Installed"))
                .unwrap()
                .name,
            "Installed"
        );
        assert_eq!(tool(None, None, |_| None, || None).unwrap_err(), NO_PROTON);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_local_errors_never_request_a_steam_handoff() {
        use super::super::{LaunchMode, checked_mode_for_launch, checked_mode_with_host, prefer_official, set_prefer_official};
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("steamapps/common/Arcade");
        let mut app = model::OwnedApp {
            app_id: 4_000_000_227,
            launch: vec![native("Arcade", "")],
            ..Default::default()
        };
        set_prefer_official(true);
        assert!(!prefer_official());
        for online in [false, true] {
            assert_eq!(checked_mode_for_launch(&app, &dir, 0, online).unwrap_err(), LIBRARY);
        }
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(checked_mode_with_host(&app, &dir, 0, true).unwrap_err(), GAME_FILE);
        fs::write(dir.join("Arcade"), b"placeholder").unwrap();
        for online in [false, true] {
            let mode = checked_mode_for_launch(&app, &dir, 0, online).unwrap();
            assert!(matches!(mode, LaunchMode::NoSteam { .. }));
            assert!(mode.uses_aurora_sync());
        }
        // A valid game with an explicit requirement keeps the confirmation.
        app.categories.push(super::super::CATEGORY_VAC);
        assert!(matches!(
            checked_mode_with_host(&app, &dir, 0, true),
            Ok(LaunchMode::OfficialSteam { anti_cheat }) if anti_cheat == "Valve Anti-Cheat"
        ));
        fs::remove_file(dir.join("Arcade")).unwrap();
        assert_eq!(checked_mode_with_host(&app, &dir, 0, true).unwrap_err(), GAME_FILE);
        assert!(!base.path().join("steamapps/compatdata").exists());
    }

    // Two reproductions of the observed Linux+Windows and Windows-only
    // launch-option shapes. Never run a game or read a user's own prefix.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_sd_linux_stays_native_with_only_linux_files() {
        use super::super::{DEFAULT_PROTON, linux::plan_at};
        let sd = tempfile::tempdir().unwrap();
        let apps = sd.path().join("steamapps");
        let dir = apps.join("common/街机 游戏");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ARCADE"), b"placeholder").unwrap();
        let app = model::OwnedApp {
            app_id: 4_000_000_225,
            launch: vec![
                LaunchOption {
                    executable: "arcade.exe".into(),
                    os_list: "windows".into(),
                    ..Default::default()
                },
                native("ARCADE", ""),
            ],
            ..Default::default()
        };
        let plan = plan_at(&app, &dir, None, None, Some("Removed".into())).unwrap();
        assert!(!plan.uses_proton());
        assert_eq!(plan.exe(&dir), dir.join("ARCADE"));
        assert_eq!(
            plan_at(&app, &dir, None, Some(DEFAULT_PROTON.into()), None).err().unwrap(),
            CHOICE
        );
        assert!(!apps.join("compatdata").exists());
        assert!(!apps.join("shadercache").exists());
        fs::remove_file(dir.join("ARCADE")).unwrap();
        assert_eq!(plan_at(&app, &dir, None, None, None).err().unwrap(), GAME_FILE);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_windows_resolves_arm_runtime_before_touching_prefix() {
        use super::super::linux::plan_at;
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("steamapps");
        let game = apps.join("common").join("冒险 Game");
        let custom = root.path().join("compatibilitytools.d").join("兼容工具 Probe");
        let tool = "Aurora-Test-Fixture-ARM64";
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&custom).unwrap();
        fs::write(game.join("冒险 Adventure.exe"), b"MZ").unwrap();
        fs::write(custom.join("proton"), b"").unwrap();
        fs::write(
            custom.join("compatibilitytool.vdf"),
            format!(r#""compatibilitytools" {{ "compat_tools" {{ "{tool}" {{ "install_path" "." }} }} }}"#),
        )
        .unwrap();
        fs::write(
            custom.join("toolmanifest.vdf"),
            r#""manifest" { "require_tool_appid" "4185400" }"#,
        )
        .unwrap();
        let app = model::OwnedApp {
            app_id: 4_000_000_226,
            launch: vec![LaunchOption {
                executable: "冒险 Adventure.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let plan = |chosen: &str| plan_at(&app, &game, Some(root.path().to_path_buf()), Some(chosen.into()), None);
        assert_eq!(plan("Missing-Odin-Fixture").err().unwrap(), missing_tool_message("Missing-Odin-Fixture"));
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        let runtime = apps.join("common").join("SteamLinuxRuntime_4-arm64");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(
            apps.join("appmanifest_4185400.acf"),
            r#""AppState" { "appid" "4185400" "installdir" "SteamLinuxRuntime_4-arm64" }"#,
        )
        .unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        use std::os::unix::fs::PermissionsExt;
        let entry = runtime.join("_v2-entry-point");
        fs::create_dir(&entry).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        fs::remove_dir(&entry).unwrap();
        fs::write(&entry, []).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME_PERMISSION);
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        let selected = plan(tool).unwrap();
        assert!(selected.uses_proton());
        assert!(!apps.join("compatdata").exists());
        assert!(!apps.join("shadercache").exists());
        // Even a subsequent disconnect must not silently remove the runtime.
        fs::remove_file(&entry).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        assert_eq!(selected.command(&app, &game).unwrap_err(), RUNTIME);
        assert!(selected.in_prefix(&app, &game, "unused", &[]).is_none());
        assert!(!apps.join("compatdata").exists());
        fs::write(&entry, []).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(selected.command(&app, &game).unwrap_err(), RUNTIME_PERMISSION);
        assert!(selected.in_prefix(&app, &game, "unused", &[]).is_none());
        assert!(!apps.join("compatdata").exists());
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(apps.join("compatdata"), b"existing file").unwrap();
        assert_eq!(plan(tool).err().unwrap(), PREFIX);
        assert_eq!(selected.command(&app, &game).unwrap_err(), PREFIX);
        assert_eq!(fs::read(apps.join("compatdata")).unwrap(), b"existing file");
        fs::remove_file(apps.join("compatdata")).unwrap();
        let cmd = selected.command(&app, &game).unwrap();
        assert_eq!(cmd.get_program(), entry.as_os_str());
        assert_eq!(cmd.get_current_dir(), Some(game.as_path()));
        assert_eq!(cmd.get_args().last(), Some(game.join("冒险 Adventure.exe").as_os_str()));
        assert!(cmd.get_args().any(|a| a == custom.join("proton").as_os_str()));
        let prefix = apps.join("compatdata").join(app.app_id.to_string());
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && v == Some(prefix.as_os_str()))
        );
        assert!(!apps.join("compatdata/0").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pv_dirs_keep_distinct_existing_directories_in_order_without_adding_any() {
        use std::os::unix::fs::symlink;
        let fixture = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(fixture.path()).unwrap();
        let lib = base.join("overlay lib");
        let manifests = base.join("implicit_layer.d");
        let alias = base.join("alias");
        let file = base.join("manifest.json");
        fs::create_dir(&lib).unwrap();
        fs::create_dir(&manifests).unwrap();
        fs::write(&file, b"{}").unwrap();
        symlink(&lib, &alias).unwrap();

        let expected = std::env::join_paths([&lib, &manifests]).unwrap();
        let raw = format!(":{}//./:{}:{}:{}:{}:{}:{}:relative:/usr:/",
            lib.display(), base.join("missing").display(), manifests.display(), file.display(),
            alias.display(), lib.display(), lib.join("../implicit_layer.d").display());
        let review = verified_pv_list(OsStr::new(&raw));
        assert_eq!(review.rejected.get(&PvReject::DirectoryMissing), Some(&1));
        assert_eq!(review.rejected.get(&PvReject::SymlinkOrDanglingLink), Some(&1));
        assert_eq!(review.rejected.get(&PvReject::NotDirectory), Some(&1));
        assert_eq!(review.rejected.get(&PvReject::ReservedRoot), Some(&2));
        assert_eq!(review.finish("test"), Some(expected));
        assert!(!base.join("missing").exists());
        assert!(verified_pv_directory(&lib.join("bad:entry")).is_err());
        for name in ["two:dirs", "two\ndirs", "two\rdirs"] {
            let dir = base.join(name);
            fs::create_dir(&dir).unwrap();
            assert!(verified_pv_directory(&dir).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pv_rejects_dangling_parent_and_control_list_without_echoing_private_data() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let dangling = base.join("personal-label");
        std::os::unix::fs::symlink(base.join("absent"), &dangling).unwrap();
        for link in [&dangling, &dangling.join("nested")] {
            assert_eq!(verified_pv_directory(link), Err(PvReject::SymlinkOrDanglingLink));
        }
        let raw = format!("secret label\n:{}", base.display());
        let review = verified_pv_list(OsStr::new(&raw));
        assert!(review.dirs.is_empty());
        assert_eq!(review.rejected, [(PvReject::ControlCharacter, 1)].into_iter().collect());
        assert_eq!(unavailable_pv_directory(Path::new("/run/media/sd/steamapps"), std::io::ErrorKind::NotFound),
            PvReject::RemovableLibraryUnavailable);
        assert_eq!(unavailable_pv_directory(Path::new("/run/media/sd/steamapps"), std::io::ErrorKind::PermissionDenied),
            PvReject::AccessUnavailable);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn compat_libraries_keep_valid_inherited_order_and_never_reinstall_rejected_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let inside = base.join("internal/steamapps");
        let sd = base.join("sd/steamapps");
        let inherited = base.join("extra");
        let alias = base.join("alias");
        for p in [&inside, &sd, &inherited] { fs::create_dir_all(p).unwrap(); }
        std::os::unix::fs::symlink(&inherited, &alias).unwrap();
        let prior = std::env::join_paths([&inherited, &alias, &sd, &inherited]).unwrap();
        let expected = std::env::join_paths([&sd, &inside, &inherited]).unwrap();
        assert_eq!(compat_library_paths(Some(&sd), inside.parent().unwrap(), &inside.join("common/Proton"),
            None, Some(&prior)), Some(expected));
        let bad = OsStr::new("invalid\n:/usr");
        assert_eq!(compat_library_paths(Some(&alias), Path::new(""), Path::new(""), None, Some(bad)), None);
        let tool = local::compat::CompatTool {
            app_id: None, name: "fixture".into(), display: "fixture".into(), dir: base.clone(), runtime_app: None,
        };
        let mut cmd = Command::new("not-run");
        cmd.env("STEAM_COMPAT_LIBRARY_PATHS", "old");
        configure_proton_env_with(&mut cmd, &tool, None, &base, &base, &base,
            Some(&alias), 42, None, Some(bad), None);
        assert!(cmd.get_envs().any(|(k, v)| k == OsStr::new("STEAM_COMPAT_LIBRARY_PATHS") && v.is_none()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pv_env_preserves_explicit_overrides_removals_and_unrelated_variables() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(fixture.path()).unwrap();
        let key = "PRESSURE_VESSEL_FILESYSTEMS_RO";
        let mut cmd = Command::new("unused-fixture");
        let read = |c: &Command| c.get_envs().find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, value)| value.map(OsStr::to_os_string));
        filter_pv_env(&mut cmd, key, None);
        assert_eq!(read(&cmd), None);
        let inherited = format!("{}::{}", dir.display(), dir.display());
        filter_pv_env(&mut cmd, key, Some(OsStr::new(&inherited)));
        assert_eq!(read(&cmd), Some(Some(dir.as_os_str().to_owned())));

        cmd.env("PRESSURE_VESSEL_FILESYSTEMS_RW", "unchanged");
        for bad in [format!("foo\n:{}", dir.display()), format!("foo\\:{}", dir.display()), "relative".into()] {
            cmd.env(key, bad);
            filter_pv_env(&mut cmd, key, Some(dir.as_os_str()));
            assert_eq!(read(&cmd), Some(None), "do not fall back to the inherited list");
        }
        cmd.env_remove(key);
        filter_pv_env(&mut cmd, key, Some(dir.as_os_str()));
        assert_eq!(read(&cmd), Some(None));
        assert!(cmd.get_envs().any(|(k, v)| k == "PRESSURE_VESSEL_FILESYSTEMS_RW" && v == Some(OsStr::new("unchanged"))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proton_env_filters_prior_pv_and_manifest_dirs_through_existing_api() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(fixture.path()).unwrap();
        let source = format!("{}:{}:{}", dir.display(), dir.join("absent").display(), dir.display());
        for tool_name in ["proton_11-arm64", "GE-Proton", "Proton-Experimental"] {
            let tool = local::compat::CompatTool {
                app_id: None, name: tool_name.into(), display: tool_name.into(),
                dir: dir.clone(), runtime_app: None,
            };
            let mut cmd = Command::new("unused-fixture");
            for key in ["PRESSURE_VESSEL_FILESYSTEMS_RO", "VK_ADD_IMPLICIT_LAYER_PATH"] {
                cmd.env(key, &source);
            }
            configure_proton_env(&mut cmd, &tool, None, &dir, &dir, &dir, None, 1);
            for key in ["PRESSURE_VESSEL_FILESYSTEMS_RO", "VK_ADD_IMPLICIT_LAYER_PATH"] {
                assert!(cmd.get_envs().any(|(k, v)| k == OsStr::new(key) && v == Some(dir.as_os_str())));
            }
        }
    }

    #[test]
    fn proton_arm64_env_preserves_fex_and_scrubs_stale_host_wine_vars() {
        use std::collections::HashMap;
        let fixture = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(fixture.path()).unwrap();
        let steam = base.join("internal/Steam");
        let tool = steam.join("steamapps/common/Proton 11.0 (ARM64)");
        let rt = steam.join("steamapps/common/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        let sd = base.join("sd/SteamLibrary/steamapps");
        let game = sd.join("common/TUNIC");
        let pfx = sd.join("compatdata/553420");
        let extra = base.join("extra/lib/steamapps");
        for dir in [&sd, &steam.join("steamapps"), &extra] { fs::create_dir_all(dir).unwrap(); }
        let (steam_root, tool_dir, runtime_entry) = (steam.as_path(), tool.as_path(), rt.as_path());
        let (game_lib, install_dir, data) = (sd.as_path(), game.as_path(), pfx.as_path());
        let arm_tool = local::compat::CompatTool {
            app_id: Some(4_628_740),
            name: "proton_11-arm64".into(),
            display: "Proton 11.0 (ARM64)".into(),
            dir: tool_dir.to_path_buf(),
            runtime_app: Some(4_185_400),
        };

        let mut cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut cmd,
            &arm_tool,
            Some(runtime_entry),
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            Some(OsStr::new("/extra/tools")),
            Some(extra.as_os_str()),
            None,
        );
        let envs: HashMap<OsString, Option<OsString>> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        for &key in STALE_WINE_ENV {
            assert_eq!(envs.get(OsStr::new(key)), Some(&None), "stale {key} must be scrubbed");
        }
        assert_eq!(envs.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("1"))));
        let tool_paths: Vec<PathBuf> = std::env::split_paths(
            envs.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")).unwrap().as_ref().unwrap(),
        )
        .collect();
        assert_eq!(
            tool_paths,
            vec![
                tool_dir.to_path_buf(),
                runtime_entry.parent().unwrap().to_path_buf(),
                PathBuf::from("/extra/tools"),
            ]
        );
        let lib_paths: Vec<PathBuf> = std::env::split_paths(
            envs.get(OsStr::new("STEAM_COMPAT_LIBRARY_PATHS")).unwrap().as_ref().unwrap(),
        )
        .collect();
        assert_eq!(
            lib_paths,
            vec![
                game_lib.to_path_buf(),
                steam_root.join("steamapps"),
                extra.clone(),
            ]
        );

        // User Launch Options (FEX_*, PROTON_*, WINEDLLOVERRIDES, explicit PROTON_USE_ARM64=0)
        // must be preserved and win over Aurora defaults.
        let opts = super::super::UserOptions::parse(
            r#"FEX_TSOENABLED=1 FEX_MULTIBLOCK=1 PROTON_LOG=1 PROTON_USE_ARM64=0 WINEDLLOVERRIDES="dinput8=n,b" %command% -windowed"#,
        );
        let wrapped = opts.wrap(cmd);
        let wrapped_envs: HashMap<OsString, Option<OsString>> = wrapped
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(wrapped_envs.get(OsStr::new("FEX_TSOENABLED")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("FEX_MULTIBLOCK")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("PROTON_LOG")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("0"))));
        assert_eq!(
            wrapped_envs.get(OsStr::new("WINEDLLOVERRIDES")),
            Some(&Some(OsString::from("dinput8=n,b")))
        );

        // Respect an inherited PROTON_USE_ARM64 setting without clobbering it.
        let mut inherited_cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut inherited_cmd,
            &arm_tool,
            Some(runtime_entry),
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            None,
            None,
            Some(OsStr::new("0")),
        );
        assert!(inherited_cmd.get_envs().all(|(k, _)| k != OsStr::new("PROTON_USE_ARM64")));

        // An x86 Proton tool must not receive PROTON_USE_ARM64=1.
        let x86_tool = local::compat::CompatTool {
            app_id: Some(4_628_710),
            name: "proton_11".into(),
            display: "Proton 11.0".into(),
            dir: PathBuf::from("/internal/Steam/steamapps/common/Proton 11.0"),
            runtime_app: Some(4_183_110),
        };
        let mut x86_cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut x86_cmd,
            &x86_tool,
            None,
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            None,
            None,
            None,
        );
        assert!(x86_cmd.get_envs().all(|(k, _)| k != OsStr::new("PROTON_USE_ARM64")));
    }

    #[test]
    fn non_gamescope_wsi_guard_scrubs_stale_enable_without_overriding_user_or_gamescope() {
        let mut cmd = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut cmd, Some(OsStr::new("wayland-0")), None, None);
        assert!(cmd.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));
        assert!(cmd.get_envs().any(|(k, v)| k == "DISABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("1"))));

        // Inherited DISABLE_GAMESCOPE_WSI is preserved while stale ENABLE is still scrubbed.
        let mut inherited = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut inherited, Some(OsStr::new("wayland-0")), None, Some(OsStr::new("0")));
        assert!(inherited.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));
        assert!(inherited.get_envs().all(|(k, _)| k != "DISABLE_GAMESCOPE_WSI"));

        let mut hidden = Command::new("/bin/true");
        hidden.env_remove("WAYLAND_DISPLAY");
        scrub_non_gamescope_wsi(&mut hidden, Some(OsStr::new("wayland-0")), None, None);
        assert_eq!(hidden.get_envs().count(), 1);
        let mut delegated = Command::new("/bin/true");
        delegated.env("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-1");
        scrub_non_gamescope_wsi(&mut delegated, Some(OsStr::new("wayland-0")), None, None);
        assert_eq!(delegated.get_envs().count(), 1);
        // Inside Gamescope, WSI variables stay untouched.
        let mut gs = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut gs, Some(OsStr::new("wayland-0")), Some(OsStr::new("gamescope-0")), None);
        assert_eq!(gs.get_envs().count(), 0);

        // Explicit user Launch Option wins over the guard.
        let mut explicit = Command::new("/bin/true");
        explicit.env("ENABLE_GAMESCOPE_WSI", "1");
        scrub_non_gamescope_wsi(&mut explicit, Some(OsStr::new("wayland-0")), None, None);
        assert!(explicit.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("1"))));
        assert!(explicit.get_envs().all(|(k, _)| k != "DISABLE_GAMESCOPE_WSI"));
    }

    #[test]
    fn direct_proton_recheck_enforces_execute_bits_and_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("proton");
        assert_eq!(check_tool_script(&script, true), Err(MISSING_TOOL));
        assert_eq!(check_tool_script(&script, false), Err(MISSING_TOOL));
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(check_tool_script(&script, true), Err(PROTON_PERMISSION));
        assert_eq!(check_tool_script(&script, false), Ok(()));
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(check_tool_script(&script, true), Ok(()));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn tunic_arm64_reuses_armada_compat_mapping_read_only_and_builds_clean_command() {
        use super::super::linux::plan_at;
        use std::os::unix::fs::PermissionsExt;

        let internal = tempfile::tempdir().unwrap();
        let sd = tempfile::tempdir().unwrap();
        let internal_apps = internal.path().join("steamapps");
        let sd_apps = sd.path().join("steamapps");
        let tunic_dir = sd_apps.join("common").join("TUNIC");
        fs::create_dir_all(&tunic_dir).unwrap();
        fs::write(tunic_dir.join("TUNIC.exe"), b"MZ").unwrap();

        let proton_dir = internal_apps.join("common").join("Proton 11.0 (ARM64)");
        let runtime_dir = internal_apps.join("common").join("SteamLinuxRuntime_4-arm64");
        fs::create_dir_all(&proton_dir).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(proton_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(proton_dir.join("proton"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            proton_dir.join("toolmanifest.vdf"),
            r#""manifest" { "require_tool_appid" "4185400" }"#,
        )
        .unwrap();
        fs::write(
            internal_apps.join("appmanifest_4628740.acf"),
            r#""AppState" { "appid" "4628740" "name" "Proton 11.0" "installdir" "Proton 11.0 (ARM64)" }"#,
        )
        .unwrap();
        let entry = runtime_dir.join("_v2-entry-point");
        fs::write(&entry, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            internal_apps.join("appmanifest_4185400.acf"),
            r#""AppState" { "appid" "4185400" "name" "Steam Linux Runtime 4.0 (arm64)" "installdir" "SteamLinuxRuntime_4-arm64" }"#,
        )
        .unwrap();

        // Armada Control compat mapping in config.vdf (with UTF-8 BOM).
        let cfg_dir = internal.path().join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let mut cfg_bytes = vec![0xEF, 0xBB, 0xBF];
        cfg_bytes.extend_from_slice(
            br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"553420"
					{
						"name"		"proton_11_arm64"
						"config"	""
						"priority"	"250"
					}
				}
			}
		}
	}
}
"#,
        );
        fs::write(&cfg_path, &cfg_bytes).unwrap();

        let app = model::OwnedApp {
            app_id: 553_420,
            name: "TUNIC".into(),
            launch: vec![LaunchOption {
                executable: "TUNIC.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let selected = plan_at(&app, &tunic_dir, Some(internal.path().to_path_buf()), None, None).unwrap();
        assert!(selected.uses_proton());
        assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes, "config.vdf must remain read-only");
        assert!(!sd_apps.join("compatdata").exists(), "plan_at must stay read-only");

        let cmd = selected.command(&app, &tunic_dir).unwrap();
        assert_eq!(cmd.get_program(), entry.as_os_str());
        assert!(cmd.get_args().any(|a| a == proton_dir.join("proton").as_os_str()));
        assert_eq!(cmd.get_args().last(), Some(tunic_dir.join("TUNIC.exe").as_os_str()));

        let tool_paths: Vec<PathBuf> = cmd
            .get_envs()
            .find_map(|(k, v)| if k == "STEAM_COMPAT_TOOL_PATHS" { v } else { None })
            .map(|v| std::env::split_paths(v).collect())
            .unwrap();
        assert!(tool_paths.contains(&proton_dir));
        assert!(tool_paths.contains(&runtime_dir));

        let lib_paths: Vec<PathBuf> = cmd
            .get_envs()
            .find_map(|(k, v)| if k == "STEAM_COMPAT_LIBRARY_PATHS" { v } else { None })
            .map(|v| std::env::split_paths(v).collect())
            .unwrap();
        assert!(lib_paths.contains(&sd_apps));
        assert!(lib_paths.contains(&internal_apps));

        for &key in STALE_WINE_ENV {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
        assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes);
    }

    #[test]
    fn g02a_missing_selected_proton_tool_never_escalates_or_mutates_other_configs() {
        use super::super::runtime_config::{
            AppRuntimeConfig, OrdinaryLaunchFault, SCHEMA_VERSION, load_from, save_to,
            should_request_steam_handoff_for_mode,
        };
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let aurora_cfg = tmp.path().join("aurora");
        let steam_cfg = tmp.path().join("steam/config/config.vdf");
        let local_cfg = tmp.path().join("steam/userdata/100/config/localconfig.vdf");
        fs::create_dir_all(steam_cfg.parent().unwrap()).unwrap();
        fs::create_dir_all(local_cfg.parent().unwrap()).unwrap();
        let steam_bytes = b"\"InstallConfigStore\" { \"CompatToolMapping\" {} }";
        let local_bytes = b"\"UserLocalConfigStore\" { \"apps\" {} }";
        fs::write(&steam_cfg, steam_bytes).unwrap();
        fs::write(&local_cfg, local_bytes).unwrap();

        let other_cfg = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11-arm64".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: true,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(&aurora_cfg, 1145360, &other_cfg).unwrap();

        let lookup = |name: &str| {
            (name == "Installed").then(|| local::compat::CompatTool {
                name: name.to_string(),
                display: name.to_string(),
                app_id: None,
                runtime_app: Some(1),
                dir: tmp.path().join("custom"),
            })
        };

        let deleted_err = tool(Some("Deleted-Proton"), Some("Installed"), lookup, || panic!("must not fall back"))
            .unwrap_err();
        assert_eq!(deleted_err, missing_tool_message("Deleted-Proton"));
        assert!(deleted_err.contains("Deleted-Proton"));
        let deleted_diag = diagnose_launch_error(&deleted_err);
        assert_eq!(deleted_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(!deleted_diag.should_request_steam_handoff);
        assert!(!deleted_diag.may_start_steam_or_host);
        assert!(!deleted_diag.mutates_steam_vdf);
        assert!(!should_request_steam_handoff_for_mode(&Err(deleted_err)));

        for bad_local in ["   ", "proton\0bad"] {
            let err = tool(Some(bad_local), Some("Installed"), lookup, || panic!("must not fall back"))
                .unwrap_err();
            assert_eq!(err, MISSING_TOOL, "local: {bad_local:?}");
            let diag = diagnose_launch_error(&err);
            assert_eq!(diag.fault, OrdinaryLaunchFault::MissingCompatTool);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
            assert!(!should_request_steam_handoff_for_mode(&Err(err)));
        }

        let global_err = tool(None, Some("Removed-Global"), lookup, || panic!("must not fall back"))
            .unwrap_err();
        assert_eq!(global_err, missing_global_message("Removed-Global"));
        assert!(global_err.contains("Removed-Global"));
        let global_diag = diagnose_launch_error(&global_err);
        assert_eq!(global_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(!global_diag.should_request_steam_handoff);

        let script = tmp.path().join("broken-proton/proton");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let perm_err = check_tool_script(&script, true).unwrap_err();
        assert_eq!(perm_err, PROTON_PERMISSION);
        let perm_diag = diagnose_launch_error(perm_err);
        assert_eq!(perm_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(!perm_diag.should_request_steam_handoff);

        assert_eq!(load_from(&aurora_cfg, 1145360), other_cfg);
        assert_eq!(fs::read(&steam_cfg).unwrap(), steam_bytes);
        assert_eq!(fs::read(&local_cfg).unwrap(), local_bytes);
    }

    #[test]
    fn g02a_unmounted_sd_card_and_missing_manifest_stop_cleanly_without_cross_drive_fallback() {
        use super::super::runtime_config::OrdinaryLaunchFault;

        let tmp = tempfile::tempdir().unwrap();
        // Healthy internal copy on another drive must never be silently substituted.
        let internal_game = tmp.path().join("internal/steamapps/common/Arcade");
        fs::create_dir_all(&internal_game).unwrap();
        fs::write(
            tmp.path().join("internal/steamapps/appmanifest_42.acf"),
            "\"AppState\" { \"appid\" \"42\" \"installdir\" \"Arcade\" }",
        )
        .unwrap();

        let sd_path = Path::new("/run/media/mmcblk0p1/SteamLibrary/steamapps/common/Arcade");
        let sd_diag = check_library_preflight(42, sd_path, true).unwrap_err();
        assert_eq!(sd_diag.fault, OrdinaryLaunchFault::UnmountedLibraryOrManifest);
        assert_eq!(sd_diag.message, REMOVABLE_LIBRARY);
        assert!(!sd_diag.should_request_steam_handoff);
        assert!(!sd_diag.may_start_steam_or_host);
        assert!(!sd_diag.mutates_steam_vdf);
        assert!(sd_diag.recovery.contains("SD card"));

        // Present folder without appmanifest_<id>.acf in that library fails closed.
        let stub_game = tmp.path().join("sd_stub/steamapps/common/Arcade");
        fs::create_dir_all(&stub_game).unwrap();
        let manifest_diag = check_library_preflight(42, &stub_game, true).unwrap_err();
        assert_eq!(manifest_diag.fault, OrdinaryLaunchFault::UnmountedLibraryOrManifest);
        assert_eq!(manifest_diag.message, MISSING_MANIFEST);
        assert!(!manifest_diag.should_request_steam_handoff);
        assert!(!tmp.path().join("sd_stub/steamapps/compatdata").exists());

        // App 0 is always rejected before touching compatdata/0.
        assert_eq!(prefix(&internal_game, 0).unwrap_err(), NO_OPTION);
        assert!(!tmp.path().join("internal/steamapps/compatdata").exists());
        assert!(check_library_preflight(42, &internal_game, true).is_ok());
        // The right filename on the selected drive cannot authorize another app or folder.
        let acf = stub_game.parent().unwrap().parent().unwrap().join("appmanifest_42.acf");
        for wrong in [
            r#""AppState" { "appid" "43" "installdir" "Arcade" }"#,
            r#""AppState" { "appid" "42" "installdir" "Other" }"#,
            "not a manifest",
        ] {
            fs::write(&acf, wrong).unwrap();
            let diag = check_library_preflight(42, &stub_game, true).unwrap_err();
            assert!(!diag.should_request_steam_handoff && !diag.may_start_steam_or_host);
        }
    }

    #[test]
    fn g02a_stale_preferences_broken_wrappers_invalid_env_offline_and_url_errors_never_escalate() {
        use super::super::runtime_config::{
            OrdinaryLaunchFault, validate_per_game_launch_options_with_strict,
        };

        // Case-insensitive @NATIVE works; corrupt/blank preferences fail with STALE_PREFERENCE.
        validate_choice(Some("@NATIVE"), true, false).unwrap();
        assert_eq!(validate_choice(Some("@NATIVE"), false, true).unwrap_err(), CHOICE);
        let long_pref = "x".repeat(257);
        for corrupt in ["   ", "proton\0bad", long_pref.as_str()] {
            let err = validate_choice(Some(corrupt), true, true).unwrap_err();
            assert_eq!(err, STALE_PREFERENCE, "choice: {corrupt:?}");
            let diag = diagnose_launch_error(&err);
            assert_eq!(diag.fault, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
        }

        // Every ordinary odin_launch fault maps to should_request_steam_handoff == false.
        for (err, expected) in [
            (LIBRARY, OrdinaryLaunchFault::UnmountedLibraryOrManifest),
            (MISSING_MANIFEST, OrdinaryLaunchFault::UnmountedLibraryOrManifest),
            (MISSING_TOOL, OrdinaryLaunchFault::MissingCompatTool),
            (MISSING_GLOBAL, OrdinaryLaunchFault::MissingCompatTool),
            (PROTON_PERMISSION, OrdinaryLaunchFault::MissingCompatTool),
            (PROTON_ACCESS, OrdinaryLaunchFault::MissingCompatTool),
            (RUNTIME, OrdinaryLaunchFault::MissingCompatTool),
            (RUNTIME_PERMISSION, OrdinaryLaunchFault::MissingCompatTool),
            (ROOT, OrdinaryLaunchFault::MissingCompatTool),
            (NO_PROTON, OrdinaryLaunchFault::MissingCompatTool),
            (PREFIX, OrdinaryLaunchFault::UnavailablePrefix),
            (GAME_FILE, OrdinaryLaunchFault::MissingExecutable),
            (WORKING_DIR, OrdinaryLaunchFault::MissingExecutable),
            (NO_BUILD, OrdinaryLaunchFault::MissingExecutable),
            (GAME_ACCESS, OrdinaryLaunchFault::MissingExecutable),
            (CHOICE, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions),
            (STALE_PREFERENCE, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions),
            (OFFLINE_UNAVAILABLE, OrdinaryLaunchFault::OfflineUnavailable),
            (EXTERNAL_URL_ERROR, OrdinaryLaunchFault::ExternalUrlOrNonDrmError),
        ] {
            let diag = diagnose_launch_error(err);
            assert_eq!(diag.fault, expected, "err: {err}");
            assert!(!diag.should_request_steam_handoff, "err: {err}");
            assert!(!diag.may_start_steam_or_host, "err: {err}");
            assert!(!diag.mutates_steam_vdf, "err: {err}");
        }

        // Broken wrapper / invalid env returns a clear diagnostic without Steam escalation.
        for bad in ["steam %command%", "unknown-wrapper %command%", "LD_PRELOAD=/tmp/x.so %command%"] {
            // Legacy strict-mode behavior (AURORA_DECKY_STRICT_CONSENT=1).
            let diag = validate_per_game_launch_options_with_strict(bad, true).unwrap_err();
            assert_eq!(diag.fault, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
        }
    }

    #[test]
    fn g05_two_app_ids_isolate_proton_args_env_and_wayland_preferences_without_mutating_steam_vdf() {
        use super::super::UserOptions;
        use super::super::runtime_config::{
            AppRuntimeConfig, BinaryKind, CompatToolEligibilityError, CompatToolOrigin, DiscoveredTool,
            EffectiveRuntime, ENV_DISABLE_WINE_WAYLAND_OVERLAY, ENV_PROTON_ENABLE_WAYLAND, ProtonWaylandContext,
            ProtonWaylandPreference, ProtonWaylandState, ResolveInput, SCHEMA_VERSION,
            apply_proton_wayland_to_command, load_from, named_compat_tool_eligibility, resolve_runtime, save_to,
        };
        use std::collections::HashMap;

        let tmp = tempfile::tempdir().unwrap();
        let aurora_cfg = tmp.path().join("aurora");
        let steam_cfg = tmp.path().join("steam/config/config.vdf");
        let local_cfg = tmp.path().join("steam/userdata/1/config/localconfig.vdf");
        fs::create_dir_all(steam_cfg.parent().unwrap()).unwrap();
        fs::create_dir_all(local_cfg.parent().unwrap()).unwrap();
        let steam_bytes = b"\"InstallConfigStore\" { \"CompatToolMapping\" {} }";
        let local_bytes = b"\"UserLocalConfigStore\" { \"apps\" {} }";
        fs::write(&steam_cfg, steam_bytes).unwrap();
        fs::write(&local_cfg, local_bytes).unwrap();

        let cfg_a = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11-arm64".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: true,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        // A legacy B choice may still exist on disk, but the ARM64 resolver
        // must reject the unverified x86 tool without rewriting either App.
        let cfg_b_stale = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(&aurora_cfg, 553420, &cfg_a).unwrap();
        save_to(&aurora_cfg, 1145360, &cfg_b_stale).unwrap();
        assert_eq!(load_from(&aurora_cfg, 553420), cfg_a);
        assert_eq!(load_from(&aurora_cfg, 1145360), cfg_b_stale);

        let discovered = vec![
            DiscoveredTool {
                name: "proton_11-arm64".into(),
                display: "Proton 11.0 (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: "proton_11".into(),
                display: "Proton 11.0".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: false,
            },
            DiscoveredTool {
                name: "proton-experimental-arm64".into(),
                display: "Proton Experimental (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
        ];
        let resolve_for = |cfg: &AppRuntimeConfig| {
            resolve_runtime(
                &ResolveInput {
                    binary: BinaryKind::WindowsX64ViaProtonFex,
                    has_native_build: false,
                    has_windows_build: true,
                    config: cfg,
                    global_proton: None,
                    discovered_tools: &discovered,
                    steam_default_tool: None,
                    steam_forced_tool: false,
                    has_steam_drm: false,
                    anti_cheat: None,
                    verified_guest_pair_present: false,
                },
                true,
            )
        };
        let res_a = resolve_for(&load_from(&aurora_cfg, 553420));
        let rejected_b = resolve_for(&load_from(&aurora_cfg, 1145360));
        assert!(matches!(named_compat_tool_eligibility(&discovered, "proton_11", true),
            Err(CompatToolEligibilityError::IncompatibleArchitecture)));
        assert!(!rejected_b.selected_tool_valid);
        assert!(matches!(&rejected_b.effective, EffectiveRuntime::Unavailable { .. }));
        assert_eq!(rejected_b.proton_wayland, ProtonWaylandState::NotApplicable);
        assert_eq!(load_from(&aurora_cfg, 1145360), cfg_b_stale);

        // An explicitly reselected, verified ARM64 tool is a distinct App B
        // preference. Its stock GameDefault is not App A's native opt-in.
        let cfg_b = AppRuntimeConfig {
            compat_tool: Some("proton-experimental-arm64".into()), ..cfg_b_stale.clone()
        };
        save_to(&aurora_cfg, 1145360, &cfg_b).unwrap();
        assert_eq!(load_from(&aurora_cfg, 553420), cfg_a);
        let res_b = resolve_for(&load_from(&aurora_cfg, 1145360));
        assert!(res_a.selected_tool_valid && res_b.selected_tool_valid);
        assert!(matches!(&res_a.effective, EffectiveRuntime::WindowsViaProton { tool_name, .. }
            if tool_name == "proton_11-arm64"));
        assert!(matches!(&res_b.effective, EffectiveRuntime::WindowsViaProton { tool_name, .. }
            if tool_name == "proton-experimental-arm64"));
        assert_eq!(res_a.proton_wayland, ProtonWaylandState::Enabled);
        assert_eq!(res_b.proton_wayland, ProtonWaylandState::Off);

        let steam_root = Path::new("/internal/Steam");
        let wayland_ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"),
            gamescope_active: false,
            steam_input_active: false,
        };

        let arm_tool = local::compat::CompatTool {
            app_id: Some(4_628_740),
            name: "proton_11-arm64".into(),
            display: "Proton 11.0 (ARM64)".into(),
            dir: PathBuf::from("/internal/Steam/steamapps/common/Proton 11.0 (ARM64)"),
            runtime_app: Some(4_185_400),
        };
        let arm_tool_b = local::compat::CompatTool {
            app_id: Some(4_427_310),
            name: "proton-experimental-arm64".into(),
            display: "Proton Experimental (ARM64)".into(),
            dir: PathBuf::from("/internal/Steam/steamapps/common/Proton Experimental (ARM64)"),
            runtime_app: Some(4_185_400),
        };
        assert!(arm_tool.is_arm64() && arm_tool_b.is_arm64());

        // Only exercise the pure environment helper for the rejected route.
        // Never construct or launch an executable for an unavailable tool.
        for preference in [ProtonWaylandPreference::GameDefault, ProtonWaylandPreference::PreferWayland] {
            let mut rejected = Command::new("not-run");
            apply_proton_wayland_to_command(&mut rejected, preference, &rejected_b, &discovered, &wayland_ctx);
            assert_eq!(rejected.get_envs().count(), 0);
        }

        // Game A: Proton 11 ARM64 + PreferWayland + custom env & args.
        let mut cmd_a = Command::new("/internal/Steam/steamapps/common/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        configure_proton_env_with(
            &mut cmd_a,
            &arm_tool,
            None,
            steam_root,
            Path::new("/sd/SteamLibrary/steamapps/compatdata/553420"),
            Path::new("/sd/SteamLibrary/steamapps/common/TUNIC"),
            Some(Path::new("/sd/SteamLibrary/steamapps")),
            553420,
            None,
            None,
            None,
        );
        apply_proton_wayland_to_command(
            &mut cmd_a,
            ProtonWaylandPreference::PreferWayland,
            &res_a,
            &discovered,
            &wayland_ctx,
        );
        let opts_a = UserOptions::parse("FEX_TSOENABLED=1 DXVK_HDR=1 %command% -windowed");
        cmd_a.args(&opts_a.args);
        let cmd_a = opts_a.wrap(cmd_a);

        // Game B: verified Experimental ARM64 + independent GameDefault.
        // No explicit alternate display driver is synthesized.
        let mut cmd_b = Command::new("/internal/Steam/steamapps/common/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        configure_proton_env_with(
            &mut cmd_b,
            &arm_tool_b,
            None,
            steam_root,
            Path::new("/internal/Steam/steamapps/compatdata/1145360"),
            Path::new("/internal/Steam/steamapps/common/Hades"),
            Some(Path::new("/internal/Steam/steamapps")),
            1145360,
            None,
            None,
            None,
        );
        apply_proton_wayland_to_command(
            &mut cmd_b,
            ProtonWaylandPreference::GameDefault,
            &res_b,
            &discovered,
            &wayland_ctx,
        );
        let opts_b = UserOptions::parse("PROTON_LOG=1 %command% -novid");
        cmd_b.args(&opts_b.args);
        let cmd_b = opts_b.wrap(cmd_b);

        // Preview B's own explicit native Wayland choice independently of
        // its saved default. This pure command must not modify either config.
        let cfg_b_native = AppRuntimeConfig {
            prefer_wayland_proton: true, ..cfg_b.clone()
        };
        let res_b_native = resolve_for(&cfg_b_native);
        assert!(res_b_native.selected_tool_valid && res_b_native.proton_wayland.is_enabled());
        let mut cmd_b_native = Command::new("/internal/Steam/steamapps/common/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        configure_proton_env_with(
            &mut cmd_b_native,
            &arm_tool_b,
            None,
            steam_root,
            Path::new("/internal/Steam/steamapps/compatdata/1145360"),
            Path::new("/internal/Steam/steamapps/common/Hades"),
            Some(Path::new("/internal/Steam/steamapps")),
            1145360,
            None,
            None,
            None,
        );
        apply_proton_wayland_to_command(
            &mut cmd_b_native,
            ProtonWaylandPreference::PreferWayland,
            &res_b_native,
            &discovered,
            &wayland_ctx,
        );
        let opts_b_native = UserOptions::parse("PROTON_LOG=1 %command% -skipintro");
        cmd_b_native.args(&opts_b_native.args);
        let cmd_b_native = opts_b_native.wrap(cmd_b_native);

        let env_map = |cmd: &Command| -> HashMap<OsString, Option<OsString>> {
            cmd.get_envs()
                .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
                .collect()
        };
        let envs_a = env_map(&cmd_a);
        let envs_b = env_map(&cmd_b);
        let envs_b_native = env_map(&cmd_b_native);

        assert_eq!(envs_a.get(OsStr::new("STEAM_COMPAT_APP_ID")), Some(&Some(OsString::from("553420"))));
        assert_eq!(envs_a.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_a.get(OsStr::new(ENV_PROTON_ENABLE_WAYLAND)), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_a.get(OsStr::new(ENV_DISABLE_WINE_WAYLAND_OVERLAY)), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_a.get(OsStr::new("FEX_TSOENABLED")), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_a.get(OsStr::new("DXVK_HDR")), Some(&Some(OsString::from("1"))));
        assert!(!envs_a.contains_key(OsStr::new("PROTON_LOG")));
        assert_eq!(cmd_a.get_args().collect::<Vec<_>>(), vec![OsStr::new("-windowed")]);

        assert_eq!(envs_b.get(OsStr::new("STEAM_COMPAT_APP_ID")), Some(&Some(OsString::from("1145360"))));
        assert_eq!(envs_b.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("1"))));
        // B's stock GameDefault does not inherit A's explicit native opt-in.
        for key in [ENV_PROTON_ENABLE_WAYLAND, "PROTON_USE_WAYLAND", "WINE_GRAPHICS_DRIVER",
            ENV_DISABLE_WINE_WAYLAND_OVERLAY, "FEX_TSOENABLED", "DXVK_HDR"] {
            assert!(!envs_b.contains_key(OsStr::new(key)), "B default unexpectedly set {key}");
        }
        assert_eq!(envs_b.get(OsStr::new("PROTON_LOG")), Some(&Some(OsString::from("1"))));
        assert_eq!(cmd_b.get_args().collect::<Vec<_>>(), vec![OsStr::new("-novid")]);

        assert_eq!(envs_b_native.get(OsStr::new("STEAM_COMPAT_APP_ID")), Some(&Some(OsString::from("1145360"))));
        assert_eq!(envs_b_native.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_b_native.get(OsStr::new(ENV_PROTON_ENABLE_WAYLAND)), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_b_native.get(OsStr::new(ENV_DISABLE_WINE_WAYLAND_OVERLAY)), Some(&Some(OsString::from("1"))));
        assert_eq!(envs_b_native.get(OsStr::new("PROTON_LOG")), Some(&Some(OsString::from("1"))));
        for key in ["WINE_GRAPHICS_DRIVER", "FEX_TSOENABLED", "DXVK_HDR"] {
            assert!(!envs_b_native.contains_key(OsStr::new(key)));
        }
        assert!(!envs_a.contains_key(OsStr::new("WINE_GRAPHICS_DRIVER")));
        assert_eq!(cmd_b_native.get_args().collect::<Vec<_>>(), vec![OsStr::new("-skipintro")]);

        // Exact per-App compat paths as well as AppID/args/graphics flags.
        assert_eq!(envs_a.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")),
            Some(&Some(arm_tool.dir.as_os_str().to_os_string())));
        assert_eq!(envs_b.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")),
            Some(&Some(arm_tool_b.dir.as_os_str().to_os_string())));
        assert_eq!(envs_b_native.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")),
            envs_b.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")));
        assert_eq!(envs_a.get(OsStr::new("STEAM_COMPAT_DATA_PATH")),
            Some(&Some(OsString::from("/sd/SteamLibrary/steamapps/compatdata/553420"))));
        assert_eq!(envs_b.get(OsStr::new("STEAM_COMPAT_DATA_PATH")),
            Some(&Some(OsString::from("/internal/Steam/steamapps/compatdata/1145360"))));
        assert_eq!(envs_b_native.get(OsStr::new("STEAM_COMPAT_DATA_PATH")),
            envs_b.get(OsStr::new("STEAM_COMPAT_DATA_PATH")));

        assert_eq!(load_from(&aurora_cfg, 553420), cfg_a);
        assert_eq!(load_from(&aurora_cfg, 1145360), cfg_b);
        assert_eq!(fs::read(&steam_cfg).unwrap(), steam_bytes);
        assert_eq!(fs::read(&local_cfg).unwrap(), local_bytes);
    }

    #[test]
    fn g02a_external_url_launch_option_and_named_missing_tool_never_escalate() {
        use super::super::runtime_config::{OrdinaryLaunchFault, should_request_steam_handoff_for_mode};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("steamapps/common/UrlGame");
        fs::create_dir_all(&dir).unwrap();

        for url in [
            "https://example.invalid/launcher",
            "http://example.invalid/start",
            "steam://rungameid/553420",
            "mailto:help@example.invalid",
            "file:///tmp/game",
        ] {
            let err = validate(&native(url, ""), &dir).unwrap_err();
            assert_eq!(err, EXTERNAL_URL_ERROR, "url: {url}");
            let diag = diagnose_launch_error(&err);
            assert_eq!(diag.fault, OrdinaryLaunchFault::ExternalUrlOrNonDrmError);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
            assert!(!should_request_steam_handoff_for_mode(&Err(err)));
        }

        // Custom Proton tool names containing keywords like "prefix" or "sd card"
        // still classify as MissingCompatTool and name the missing tool.
        for tricky_name in ["GE-Proton-prefix-test", "Custom-sd card-Proton"] {
            let local_msg = missing_tool_message(tricky_name);
            assert!(local_msg.contains(tricky_name));
            let local_diag = diagnose_launch_error(&local_msg);
            assert_eq!(local_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
            assert!(!local_diag.should_request_steam_handoff);
            assert!(!local_diag.may_start_steam_or_host);
            assert!(!local_diag.mutates_steam_vdf);

            let global_msg = missing_global_message(tricky_name);
            assert!(global_msg.contains(tricky_name));
            let global_diag = diagnose_launch_error(&global_msg);
            assert_eq!(global_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
            assert!(!global_diag.should_request_steam_handoff);
        }
    }

    #[test]
    fn g0504_missing_compat_tool_message_round_trips_through_parser() {
        for name in ["Proton-9.0-ARM64", "GE-Proton9-20 (Custom)", "Missing-Odin-Fixture"] {
            let local_err = tool(Some(name), None, |_| None, || None).unwrap_err();
            assert_eq!(
                local_err,
                format!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.")
            );
            assert_eq!(
                super::super::proton_preflight::missing_compat_tool_name(&local_err),
                Some(name)
            );

            let global_err = tool(None, Some(name), |_| None, || None).unwrap_err();
            assert_eq!(
                super::super::proton_preflight::missing_compat_tool_name(&global_err),
                Some(name)
            );
        }
    }
}
