//! Non-Steam games added in the official client ("Add a Non-Steam Game"),
//! from `userdata/<account>/config/shortcuts.vdf` (binary KeyValues).

use std::path::{Path, PathBuf};

// Import only bounded, regular files under the selected Steam userdata tree.
const MAX_SHORTCUT_VDF_BYTES: u64 = 16 * 1024 * 1024;

fn read_shortcut_vdf(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    // The trusted library root may itself be an alias. Do not follow redirects
    // introduced by userdata, a profile/config directory, or the VDF entry.
    for dir in path.ancestors().skip(1).take(3) {
        let meta = std::fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || crate::is_symlink_or_reparse(&meta) { return None; }
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || crate::is_symlink_or_reparse(&meta) || meta.len() > MAX_SHORTCUT_VDF_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let file_meta = file.metadata().ok()?;
    if !file_meta.is_file() || crate::is_symlink_or_reparse(&file_meta) {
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
    file.take(MAX_SHORTCUT_VDF_BYTES + 1).read_to_end(&mut bytes).ok()?;
    ((bytes.len() as u64) <= MAX_SHORTCUT_VDF_BYTES).then_some(bytes)
}

/// Metadata attribution only. Neither ownership nor a matching row authorizes
/// executing its target. A Steam/VDF row remains user-controlled even when
/// a plugin publishes the same title, path or numeric id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutOrigin {
    UserCreated,
    Unattributed,
    Plugin { source_plugin: String, desktop_entry: String },
}

impl ShortcutOrigin {
    pub fn owned_by(&self, plugin: &str) -> bool {
        !plugin.is_empty()
            && matches!(self, Self::Plugin { source_plugin, .. } if source_plugin == plugin)
    }
}

/// Update a library projection, never a VDF. In particular, a row which could
/// not be attributed to its publisher is not eligible for cleanup.
pub fn retain_after_plugin_removal<T>(
    rows: &mut Vec<T>, plugin: &str, origin_of: impl Fn(&T) -> ShortcutOrigin,
) -> usize {
    let before = rows.len();
    rows.retain(|row| !origin_of(row).owned_by(plugin));
    before - rows.len()
}

/// Replace one publisher's *metadata* snapshot on reload. All other sources
/// retain their rows and display order; an absent or mismatched tag grants
/// neither ownership nor an executable launch capability.
pub fn refresh_plugin_metadata<T>(
    view: &mut Vec<(T, ShortcutOrigin)>, plugin: &str,
    snapshot: impl IntoIterator<Item = (T, ShortcutOrigin)>,
) {
    retain_after_plugin_removal(view, plugin, |(_, origin)| origin.clone());
    view.extend(snapshot.into_iter().filter(|(_, origin)| origin.owned_by(plugin)));
}

/// Subscriber and publisher use identical path and argument validation; this
/// is metadata validation only, not permission to run a program.
pub mod plugin_fields {
    pub const MAX_PATH_BYTES: usize = 1024;
    pub const MAX_ARGS_BYTES: usize = 1024;
    pub const MAX_ARGS_TOKENS: usize = 64;

    const FORBIDDEN_ROOTS: &[&str] = &["/proc", "/sys", "/dev", "/etc", "/boot", "/root"];
    const FORBIDDEN_BINARIES: &[&str] = &[
        "/bin/su",
        "/bin/sh",
        "/bin/bash",
        "/bin/dash",
        "/bin/zsh",
        "/usr/bin/su",
        "/usr/bin/sudo",
        "/usr/bin/pkexec",
        "/usr/bin/doas",
        "/usr/bin/env",
        "/usr/bin/sh",
        "/usr/bin/bash",
        "/usr/bin/dash",
        "/usr/bin/zsh",
    ];
    const ALLOWED_ICON_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "ico"];

    pub fn has_invisible(s: &str) -> bool {
        s.chars().any(|c| {
            c.is_control()
                || (c.is_whitespace() && c != ' ')
                || matches!(
                    c,
                    '\u{00ad}'
                        | '\u{061c}'
                        | '\u{180e}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                )
        })
    }

    fn validate_posix_path(raw: &str, allow_trailing_slash: bool) -> Option<String> {
        if raw.is_empty()
            || raw.len() > MAX_PATH_BYTES
            || raw.contains('\0')
            || raw.trim() != raw
            || has_invisible(raw)
        {
            return None;
        }
        if raw
            .chars()
            .any(|c| {
                matches!(
                    c,
                    '\\' | '"' | '\'' | '`' | ';' | '|' | '&' | '$' | '<' | '>' | '*' | '?' | '%' | '{' | '}' | '!' | '#'
                )
            })
        {
            return None;
        }
        if !raw.starts_with('/') {
            return None;
        }
        let path = if allow_trailing_slash && raw.len() > 1 && raw.ends_with('/') {
            &raw[..raw.len() - 1]
        } else {
            raw
        };
        if path == "/" || path.ends_with('/') {
            return None;
        }
        let mut segments = path[1..].split('/');
        let first = segments.next()?;
        if first.is_empty() || matches!(first, "." | "..") {
            return None;
        }
        for seg in segments {
            if seg.is_empty() || matches!(seg, "." | "..") {
                return None;
            }
        }
        if FORBIDDEN_ROOTS
            .iter()
            .any(|root| path == *root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/')))
        {
            return None;
        }
        Some(path.to_owned())
    }

    pub fn validate_exe(raw: &str) -> Option<String> {
        let path = validate_posix_path(raw, false)?;
        if FORBIDDEN_BINARIES.contains(&path.as_str()) {
            return None;
        }
        Some(path)
    }

    pub fn validate_start_dir(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        validate_posix_path(raw, true)
    }

    pub fn validate_icon(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        let path = validate_posix_path(raw, false)?;
        let file_name = path.rsplit('/').next()?;
        let (stem, ext) = file_name.rsplit_once('.')?;
        if stem.is_empty() || !ALLOWED_ICON_EXTS.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)) {
            return None;
        }
        Some(path)
    }

    pub fn validate_desktop_entry(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        if raw.len() > MAX_PATH_BYTES || raw.contains('\0') || raw.trim() != raw || has_invisible(raw) {
            return None;
        }
        if raw.starts_with('/') {
            let path = validate_posix_path(raw, false)?;
            let file_name = path.rsplit('/').next()?;
            let (stem, ext) = file_name.rsplit_once('.')?;
            if stem.is_empty() || !ext.eq_ignore_ascii_case("desktop") {
                return None;
            }
            return Some(path);
        }
        if raw.contains("..")
            || !raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return None;
        }
        let (stem, ext) = raw.rsplit_once('.')?;
        if stem.is_empty() || !ext.eq_ignore_ascii_case("desktop") {
            return None;
        }
        Some(raw.to_owned())
    }

    /// Collision key for *validated metadata*, not authority to open or launch
    /// a file. Keep exact validated argument spelling, including quote boundaries.
    pub fn desktop_profile_key<'a>(plugin: &'a str, entry: &'a str, args: &'a str)
        -> Option<(&'a str, &'a str, &'a str)>
    {
        let name = entry.rsplit('/').next()?;
        (!name.is_empty()).then_some((plugin, name, args))
    }

    pub fn strict_consent_from_setting(value: Option<&std::ffi::OsStr>) -> bool {
        value.is_some_and(|v| v != std::ffi::OsStr::new("0") && v != std::ffi::OsStr::new("false"))
    }

    pub fn strict_consent_enabled() -> bool {
        strict_consent_from_setting(std::env::var_os("AURORA_DECKY_STRICT_CONSENT").as_deref())
    }

    fn has_traversal_segment(s: &str) -> bool {
        s.split(['/', '\\']).any(|seg| seg == "..")
    }

    fn is_env_name(name: &str) -> bool {
        let mut bytes = name.bytes();
        let Some(first) = bytes.next() else { return false };
        (first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }

    fn is_steam_wrapper_token(token: &str) -> bool {
        if token.split_once('=').is_some_and(|(key, _)| is_env_name(key)) {
            return false;
        }
        let base = token
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        matches!(
            base.as_str(),
            "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost" | "steam-jupiter"
        )
    }

    fn valid_launch_token(token: &str, strict_consent: bool) -> bool {
        if has_traversal_segment(token) {
            return false;
        }
        if token.to_ascii_lowercase().contains("%command%")
            && (strict_consent || !token.eq_ignore_ascii_case("%command%"))
        {
            return false;
        }
        if let Some((key, val)) = token.split_once('=')
            && (has_traversal_segment(key) || has_traversal_segment(val))
        {
            return false;
        }
        true
    }

    pub fn validate_launch_options_for_mode(raw: &str, strict_consent: bool) -> Option<String> {
        if raw.len() > MAX_ARGS_BYTES || raw.contains('\0') || has_invisible(raw) {
            return None;
        }
        if raw.is_empty() {
            return Some(String::new());
        }
        if raw.contains('`') || raw.contains('$') || raw.contains('\\') {
            return None;
        }
        if strict_consent && raw.to_ascii_lowercase().contains("%command%") {
            return None;
        }
        let mut quote: Option<char> = None;
        let mut token = String::new();
        let mut has_token = false;
        let mut tokens: Vec<String> = Vec::new();
        let mut command_index: Option<usize> = None;
        for c in raw.chars().chain(std::iter::once(' ')) {
            match quote {
                Some(q) if c == q => {
                    quote = None;
                    has_token = true;
                }
                Some(_) => {
                    token.push(c);
                    has_token = true;
                }
                None if c == '"' || c == '\'' => {
                    quote = Some(c);
                    has_token = true;
                }
                None
                    if matches!(
                        c,
                        ';' | '|' | '&' | '<' | '>' | '(' | ')' | '{' | '}' | '[' | ']' | '!' | '#' | '*' | '?' | '~'
                    ) =>
                {
                    return None;
                }
                None if c.is_whitespace() => {
                    if has_token {
                        if tokens.len() >= MAX_ARGS_TOKENS
                            || !valid_launch_token(&token, strict_consent)
                        {
                            return None;
                        }
                        if token.eq_ignore_ascii_case("%command%") {
                            if command_index.is_some() {
                                return None;
                            }
                            command_index = Some(tokens.len());
                        }
                        tokens.push(std::mem::take(&mut token));
                        has_token = false;
                    }
                }
                None => {
                    token.push(c);
                    has_token = true;
                }
            }
        }
        if quote.is_some() {
            return None;
        }
        if let Some(cmd_idx) = command_index
            && tokens[..cmd_idx].iter().any(|tok| is_steam_wrapper_token(tok))
        {
            return None;
        }
        Some(raw.trim().to_owned())
    }

    pub fn validate_launch_options_strict(raw: &str) -> Option<String> {
        validate_launch_options_for_mode(raw, true)
    }

    pub fn validate_launch_options(raw: &str) -> Option<String> {
        validate_launch_options_for_mode(raw, strict_consent_enabled())
    }
}

/// Bounds and filename are shared with the Aurora-private Decky metadata writer.
pub const MAX_PLUGIN_FILE_BYTES: u64 = 512 * 1024;

pub fn plugin_shortcut_owner_tag(owner: u64) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"aurora.decky.shortcuts.owner.v1\0");
    hash.update(owner.to_le_bytes());
    format!("{:x}", hash.finalize())
}

/// Return existing user-owned desktop metadata only, never its contents or
/// permission to launch it. Unsupported platforms return None (Decky is Linux).
pub fn validate_user_desktop_entry(home: &Path, desktop_entry: &str) -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    { private_plugin_store::desktop(home, desktop_entry) }
    #[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
    { let _ = (home, desktop_entry); None }
}

/// Read one account's private, metadata-only projection. No VDF discovery, no
/// account enumeration, no store creation, no fallback to another account.
pub fn load_plugin_shortcuts(config_root: &Path, owner_steam_id: u64) -> Vec<(Shortcut, ShortcutOrigin)> {
    let dirs = directories::BaseDirs::new();
    try_load_plugin_shortcuts(config_root, owner_steam_id, dirs.as_ref().map(|d| d.home_dir()))
        .unwrap_or_default()
}

/// Fallible variant for a host that must distinguish an empty snapshot from
/// broken storage. The home directory is supplied by the host, never an RPC.
pub fn try_load_plugin_shortcuts(
    config_root: &Path, owner_steam_id: u64, home: Option<&Path>,
) -> std::io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
    try_load_plugin_shortcuts_for_mode(
        config_root,
        owner_steam_id,
        home,
        plugin_fields::strict_consent_enabled(),
    )
}

/// Fallible plugin-shortcut loader with an explicit consent mode so callers
/// and tests can exercise both default Steam-parity and strict-consent paths
/// deterministically without mutating process environment variables.
pub fn try_load_plugin_shortcuts_for_mode(
    config_root: &Path, owner_steam_id: u64, home: Option<&Path>, strict_consent: bool,
) -> std::io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    { private_plugin_store::load(config_root, owner_steam_id, home, strict_consent) }
    #[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
    { let _ = (config_root, owner_steam_id, home, strict_consent); Err(std::io::ErrorKind::Unsupported.into()) }
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod private_plugin_store {
    use super::*;
    use serde::Deserialize;
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    unsafe extern "C" { fn geteuid() -> u32; }
    fn uid() -> u32 { unsafe { geteuid() } }
    fn bad() -> io::Error { io::ErrorKind::InvalidData.into() }

    #[derive(Clone, Copy)]
    enum Kind { Directory, Metadata }

    // Every untrusted component is a single basename, relative to a pinned
    // directory. The metadata-only open never reads a .desktop file or device.
    #[cfg(target_arch = "aarch64")]
    fn child(dir: &File, name: &OsStr, kind: Kind) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::NOFOLLOW | OFlags::CLOEXEC | match kind {
            Kind::Directory => OFlags::PATH | OFlags::DIRECTORY,
            Kind::Metadata => OFlags::PATH,
        };
        openat(dir, name, flags, Mode::empty()).map(File::from).map_err(Into::into)
    }

    // The local crate links rustix on ARM64 only. On Linux x86_64 use its
    // native openat ABI directly. Do not use these ABI values on other targets.
    #[cfg(target_arch = "x86_64")]
    fn child(dir: &File, name: &OsStr, kind: Kind) -> io::Result<File> {
        use std::ffi::{CString, c_char, c_int};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" { fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int; }
        let name = CString::new(name.as_bytes()).map_err(|_| bad())?;
        const NOFOLLOW: c_int = 0o400000;
        const CLOEXEC: c_int = 0o2000000;
        const PATH: c_int = 0o10000000;
        const DIRECTORY: c_int = 0o200000;
        let flags = NOFOLLOW | CLOEXEC | match kind {
            Kind::Directory => PATH | DIRECTORY, Kind::Metadata => PATH,
        };
        let fd = unsafe { openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
    }

    fn pin_dir(path: &Path) -> io::Result<File> {
        if !path.is_absolute() || path.parent().is_none() { return Err(bad()); }
        let mut dir = File::open("/")?;
        for component in path.components() {
            match component {
                Component::RootDir => (),
                Component::Normal(name) => dir = child(&dir, name, Kind::Directory)?,
                _ => return Err(bad()),
            }
        }
        Ok(dir)
    }

    fn verify_dir(dir: &File, forbidden_mode: u32) -> io::Result<()> {
        let m = dir.metadata()?;
        if !m.is_dir() || m.uid() != uid() || m.mode() & forbidden_mode != 0 { return Err(bad()); }
        Ok(())
    }

    pub(super) fn desktop(home: &Path, entry: &str) -> Option<PathBuf> {
        if entry.is_empty() || entry.len() > plugin_fields::MAX_PATH_BYTES || entry.contains("..")
            || entry.split('/').any(|p| p == ".") || entry.contains("//")
            || ["/proc","/dev","/sys","/boot","/etc","/root"].iter().any(|p| home.starts_with(p))
        { return None; }
        let applications = home.join(".local/share/applications");
        let raw = Path::new(entry);
        let name = raw.file_name()?.to_str()?;
        if entry != name && !raw.is_absolute() { return None; }
        if raw.is_absolute() && raw != applications.join(name) { return None; }
        if raw.as_os_str().as_encoded_bytes().ends_with(b"/") { return None; }
        if !name.strip_suffix(".desktop").is_some_and(|stem| !stem.is_empty()
            && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
        { return None; }
        let mut dir = pin_dir(home).ok()?;
        verify_dir(&dir, 0o022).ok()?;
        for segment in [".local", "share", "applications"] {
            dir = child(&dir, segment.as_ref(), Kind::Directory).ok()?;
            verify_dir(&dir, 0o022).ok()?;
        }
        let m = child(&dir, name.as_ref(), Kind::Metadata).ok()?.metadata().ok()?;
        (m.is_file() && m.nlink() == 1 && m.uid() == uid() && m.mode() & 0o022 == 0)
            .then(|| applications.join(name))
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Store { format: u32, owner_tag: String, records: Vec<Row> }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        appid: u32, plugin: String, #[serde(default)] source_plugin: String, name: String,
        exe: String, start_dir: String, launch_options: String, icon: String,
        #[serde(default)] desktop_entry: String,
    }

    fn data(root: &Path, tag: &str) -> io::Result<Vec<u8>> {
        let root = pin_dir(root)?;
        verify_dir(&root, 0o077)?;
        let dir = child(&root, "decky-shortcuts".as_ref(), Kind::Directory)?;
        verify_dir(&dir, 0o077)?;
        let name = format!("{tag}.json");
        let entry = child(&dir, name.as_ref(), Kind::Metadata)?;
        let m = entry.metadata()?;
        if !m.is_file() || m.uid() != uid() || m.nlink() != 1 || m.mode() & 0o077 != 0
            || m.len() > MAX_PLUGIN_FILE_BYTES { return Err(bad()); }
        use std::os::fd::AsRawFd;
        // Only the trusted procfs handle for our pinned, verified regular file
        // is reopened for reading; no RPC/path component enters this string.
        let file = File::open(format!("/proc/self/fd/{}", entry.as_raw_fd()))?;
        let actual = file.metadata()?;
        if actual.dev() != m.dev() || actual.ino() != m.ino() || actual.uid() != uid()
            || actual.nlink() != 1 || actual.mode() & 0o077 != 0 || !actual.is_file()
            || actual.len() != m.len() { return Err(bad()); }
        let mut bytes = Vec::new();
        file.take(MAX_PLUGIN_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != m.len() { return Err(bad()); }
        Ok(bytes)
    }

    pub(super) fn load(
        root: &Path, owner: u64, home: Option<&Path>, strict_consent: bool,
    ) -> io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
        if owner == 0 { return Err(bad()); }
        let tag = plugin_shortcut_owner_tag(owner);
        let bytes = match data(root, &tag) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let rows: Store = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if rows.format != 1 || rows.owner_tag != tag || rows.records.len() > 1024 { return Err(bad()); }
        let mut ids = HashSet::new();
        let mut entries = HashSet::new();
        let mut counts = HashMap::new();
        let mut projected = Vec::new();
        for r in rows.records {
            if r.appid <= 0x8000_0000 || !ids.insert(r.appid) || r.plugin.is_empty()
                || (!r.source_plugin.is_empty() && r.source_plugin != r.plugin)
                || r.plugin.len() > 192 || r.plugin.trim() != r.plugin || plugin_fields::has_invisible(&r.plugin)
            { return Err(bad()); }
            let count = counts.entry(r.plugin.clone()).or_insert(0usize);
            *count += 1;
            if *count > 256 { return Err(bad()); }
            if !matches!(r.plugin.as_str(), "Armada Emulation" | "Armada Store")
                || r.source_plugin.is_empty() { continue; }
            if r.name.trim().is_empty() || r.name.trim() != r.name || r.name.len() > 256
                || plugin_fields::has_invisible(&r.name)
                || plugin_fields::validate_exe(&r.exe).as_deref() != Some(r.exe.as_str())
                || plugin_fields::validate_start_dir(&r.start_dir).as_deref() != Some(r.start_dir.as_str())
                || plugin_fields::validate_icon(&r.icon).as_deref() != Some(r.icon.as_str())
                || plugin_fields::validate_launch_options_for_mode(&r.launch_options, strict_consent).as_deref()
                    != Some(r.launch_options.as_str())
            { return Err(bad()); }
            let desktop_entry = if r.desktop_entry.is_empty() { String::new() } else {
                // A stale/uninstalled desktop file is not currently projectable.
                let Some(path) = home.and_then(|h| desktop(h, &r.desktop_entry)) else { continue };
                let name = path.file_name().and_then(OsStr::to_str).ok_or_else(bad)?.to_owned();
                // The file has just been pinned and verified; never deduplicate
                // by display name or normalized whitespace across argv boundaries.
                let (plugin, entry, args) = plugin_fields::desktop_profile_key(
                    &r.plugin, &name, &r.launch_options,
                ).ok_or_else(bad)?;
                if !entries.insert((plugin.to_owned(), entry.to_owned(), args.to_owned())) { return Err(bad()); }
                name
            };
            projected.push((Shortcut { name: r.name, exe: r.exe, start_dir: r.start_dir,
                launch_options: r.launch_options, icon: r.icon, hidden: false, app_id: r.appid },
                ShortcutOrigin::Plugin { source_plugin: r.source_plugin, desktop_entry }));
        }
        Ok(projected)
    }
}

/// One non-Steam game from Steam's list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shortcut {
    pub name: String,
    /// The program, without Steam's quotes.
    pub exe: String,
    pub start_dir: String,
    pub launch_options: String,
    pub icon: String,
    pub hidden: bool,
    /// Steam's id for it (a 32-bit app id of its own).
    pub app_id: u32,
}

impl Shortcut {
    /// Canonical deduplication key `(exe, start_dir, normalized_launch_options)`.
    /// Two shortcuts sharing the same executable with different launch options
    /// always produce distinct keys.
    pub fn dedup_key(&self) -> (String, String, String) {
        dedup_key(&self.exe, &self.start_dir, &self.launch_options)
    }

    /// Compare the visible choice and the exact import payload. An icon
    /// refresh alone does not change the program the player selected.
    pub fn same_import(&self, current: &Self) -> bool {
        self.app_id == current.app_id && self.name == current.name
            && self.hidden == current.hidden && self.exe == current.exe
            && self.start_dir == current.start_dir && self.launch_options == current.launch_options
    }

    /// The name to show: Steam names games added from a file after the
    /// file (`Game.exe`), so the extension goes.
    pub fn display_name(&self) -> String {
        let n = self.name.trim();
        let n = if n.is_empty() { exe_file_name(&self.exe).to_string() } else { n.to_string() };
        match n.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && ["exe", "bat", "cmd", "lnk", "sh", "appimage", "x86_64"].contains(&ext.to_lowercase().as_str()) => stem.to_string(),
            _ => n,
        }
    }
}

fn exe_file_name(exe: &str) -> &str {
    exe.trim().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("")
}

/// Steam keeps paths in double quotes.
fn unquote(s: &str) -> String {
    let s = s.trim();
    path_payload(s).to_owned()
}

// A delimiter is syntax only when paired. Quotes inside a bare POSIX
// filename are data, as are Windows path separators.
fn path_payload(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
            return inner;
        }
    }
    s
}

/// Keep unquoted paths intact. Only an explicitly closed quote followed by
/// whitespace can delimit inline arguments. Do not repair malformed targets.
fn split_exe(raw: &str) -> Option<(&str, &str)> {
    let s = raw.trim();
    let q = s.chars().next()?;
    if !matches!(q, '"' | '\'') {
        return Some((s, ""));
    }
    let (path, rest) = s.strip_prefix(q)?.split_once(q)?;
    if path.is_empty() || path.trim() != path || !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some((path, rest.trim()))
}

fn norm_dir(s: &str) -> &str {
    // A backslash is a valid filename character on Linux. Do not collapse
    // Windows drive roots or turn an absolute root into an empty directory.
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.ends_with(':') { s } else { trimmed }
}

/// Normalize launch options for deduplication: trim outer whitespace and
/// collapse runs of whitespace outside single/double quotes into a single
/// space, while preserving quoted arguments verbatim.
pub fn normalize_launch_options(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut quote: Option<char> = None;
    let mut pending_space = false;
    for c in raw.trim().chars() {
        match (quote, c) {
            (Some(q), c) if c == q => {
                out.push(c);
                quote = None;
            }
            (Some(_), c) => out.push(c),
            (None, '"' | '\'') => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                quote = Some(c);
                out.push(c);
            }
            (None, c) if c.is_whitespace() => {
                pending_space = true;
            }
            (None, c) => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                out.push(c);
            }
        }
    }
    out
}

/// Canonical deduplication key `(exe, start_dir, normalized_launch_options)`
/// so shortcuts sharing the same executable path with different launch options
/// are always treated as distinct entries.
pub fn dedup_key(exe: &str, start_dir: &str, launch_options: &str) -> (String, String, String) {
    let exe = path_payload(exe.trim()).to_owned();
    let start_dir = norm_dir(path_payload(start_dir.trim())).to_owned();
    let launch_options = normalize_launch_options(launch_options);
    (exe, start_dir, launch_options)
}

fn same_launch(a: &Shortcut, b: &Shortcut) -> bool {
    a.dedup_key() == b.dedup_key()
}

fn distinct_launches(items: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut out: Vec<Shortcut> = Vec::new();
    for s in items {
        if let Some(existing) = out.iter_mut().find(|o| o.app_id == s.app_id && same_launch(o, &s)) {
            // Never upgrade a missing app ID or visibility from another record.
            existing.hidden |= s.hidden || existing.name.is_empty() != s.name.is_empty();
            if existing.icon.is_empty() {
                existing.icon = s.icon;
            }
        } else {
            out.push(s);
        }
    }
    out
}

fn normalize_shortcuts(items: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut out = distinct_launches(items);
    let mut id_counts = std::collections::HashMap::<u32, usize>::new();
    for s in &out {
        if s.app_id != 0 {
            *id_counts.entry(s.app_id).or_insert(0) += 1;
        }
    }
    if id_counts.values().all(|&count| count == 1) {
        return out;
    }
    for s in &mut out {
        if s.app_id != 0 && id_counts.get(&s.app_id).copied().unwrap_or(0) > 1 {
            s.app_id = 0;
        }
    }
    // Clearing a reused ID can create another copy of an ID-less row.
    // Keep distinct launcher profiles and combine visibility conservatively.
    distinct_launches(out)
}

/// Match launch::shell_words and UserOptions::parse. Only a complete word
/// is a wrapper placeholder, including when quoted or written in upper case.
/// Retain the original byte offsets so no other option is reformatted.
fn command_end(s: &str) -> Result<Option<usize>, ()> {
    let mut quote = None;
    let mut word = String::new();
    let mut found = None;
    for (at, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if found.is_none() && word.eq_ignore_ascii_case("%command%") {
                    found = Some(at);
                }
                word.clear();
            }
            None => word.push(c),
        }
    }
    if quote.is_some() { Err(()) } else { Ok(found) }
}

fn merge_launch_options(inline: &str, options: &str) -> Option<String> {
    let placeholder = command_end(options).ok()?;
    if inline.is_empty() {
        return Some(options.to_owned());
    }
    // A placeholder from Exe would turn its arguments into a wrapper command.
    if command_end(inline).ok()?.is_some() {
        return None;
    }
    match placeholder {
        Some(end) => Some(format!("{} {inline}{}", &options[..end], &options[end..])),
        None if options.is_empty() => Some(inline.to_string()),
        None => Some(format!("{inline} {options}")),
    }
}

fn parse_raw(data: &[u8]) -> Vec<Shortcut> {
    let Ok(root) = vdf::binary::parse(data) else { return Vec::new() };
    let Some(list) = root.obj("shortcuts") else { return Vec::new() };
    list.iter()
        .filter_map(|(_, v)| v.as_obj())
        .filter_map(|o| {
            // The VDF reader already matches key names case-insensitively.
            let (exe, inline) = split_exe(o.str("Exe")?)?;
            // spawn_non_steam strips edge double quotes. Refuse an ambiguous
            // filename or control-corrupted payload rather than opening a different executable.
            if exe.starts_with('"')
                || exe.ends_with('"')
                || exe.chars().any(char::is_control)
                || inline.chars().any(|c| c.is_control() && c != '\t')
            {
                return None;
            }
            let options = o.str("LaunchOptions").unwrap_or_default().trim();
            if options.chars().any(|c| c.is_control() && c != '\t') {
                return None;
            }
            let start_dir = unquote(o.str("StartDir").unwrap_or_default());
            if start_dir.trim() != start_dir
                || start_dir.starts_with('"')
                || start_dir.ends_with('"')
                || start_dir.chars().any(char::is_control)
            {
                return None;
            }
            Some(Shortcut {
                name: o.str("AppName").unwrap_or_default().trim().to_string(),
                exe: exe.to_owned(),
                start_dir,
                launch_options: merge_launch_options(inline, options)?,
                icon: unquote(o.str("icon").unwrap_or_default()),
                hidden: o.str("IsHidden").is_some_and(|h| {
                    let h = h.trim();
                    !h.is_empty() && h != "0" && !h.eq_ignore_ascii_case("false")
                }),
                // Binary KeyValues encodes signed i32. Some writers emit u32 text.
                // Never truncate a corrupt wider value to another game's ID.
                app_id: o
                    .str("appid")
                    .and_then(|a| {
                        let a = a.trim();
                        a.parse::<u32>().ok().or_else(|| a.parse::<i32>().ok().map(|id| id as u32))
                    })
                    .unwrap_or(0),
            })
        })
        .collect()
}

/// Parse a `shortcuts.vdf`.
pub fn parse(data: &[u8]) -> Vec<Shortcut> {
    if data.len() as u64 > MAX_SHORTCUT_VDF_BYTES {
        return Vec::new();
    }
    normalize_shortcuts(parse_raw(data))
}

fn account_shortcut_file(userdata: &Path, id: u32) -> Option<PathBuf> {
    (id != 0).then(|| userdata.join(id.to_string()).join("config").join("shortcuts.vdf"))
}

fn is_account_dir_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| s.parse::<u32>().is_ok_and(|id| id != 0 && id.to_string() == s))
}

fn select_files(
    userdata: &Path,
    account_id: Option<u32>,
    is_file: impl Fn(&Path) -> bool,
    account_dirs: impl FnOnce(&Path) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    if let Some(id) = account_id {
        return account_shortcut_file(userdata, id).filter(|f| is_file(f)).into_iter().collect();
    }
    let mut out: Vec<PathBuf> = account_dirs(userdata)
        .into_iter()
        .filter(|d| d.file_name().is_some_and(is_account_dir_name))
        .map(|d| d.join("config").join("shortcuts.vdf"))
        .filter(|f| is_file(f))
        .collect();
    out.sort();
    out
}

/// The `shortcuts.vdf` files of a Steam install: only this account's when
/// `account_id` is `Some`, else every numeric account's on this PC.
pub fn files(steam_root: &Path, account_id: Option<u32>) -> Vec<PathBuf> {
    if steam_root.as_os_str().is_empty() {
        return Vec::new();
    }
    let userdata = steam_root.join("userdata");
    let plain_dir = |path: &Path| std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && !crate::is_symlink_or_reparse(&meta));
    if !plain_dir(&userdata) { return Vec::new(); }
    select_files(
        &userdata,
        account_id,
        |file| file.parent().is_some_and(|config| {
            config.parent().is_some_and(&plain_dir) && plain_dir(config)
        }) && std::fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && !crate::is_symlink_or_reparse(&meta)),
        |dir| std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default(),
    )
}

/// Every non-Steam game in a Steam install (see [`files`]), without
/// duplicates. A shared launcher may serve multiple game profiles or start directories.
pub fn load(steam_root: &Path, account_id: Option<u32>) -> Vec<Shortcut> {
    let mut raw = Vec::new();
    for f in files(steam_root, account_id) {
        let Some(data) = read_shortcut_vdf(&f) else { continue };
        raw.extend(parse_raw(&data));
    }
    normalize_shortcuts(raw)
}

fn unique_app_id_for_exe(shortcuts: &[Shortcut], exe: &Path) -> Option<u32> {
    if exe.as_os_str().is_empty() {
        return None;
    }
    let mut matched = shortcuts.iter().filter(|s| Path::new(&s.exe) == exe);
    let first = matched.next()?;
    if matched.next().is_some() || first.app_id == 0 {
        return None;
    }
    Some(first.app_id)
}

/// Look up Steam's non-Steam shortcut app id for `exe` (if uniquely registered in
/// `shortcuts.vdf` with a non-zero id), so Aurora can reuse Steam's Proton prefix.
pub fn app_id_for_exe(steam_root: &Path, account_id: Option<u32>, exe: &Path) -> Option<u32> {
    if steam_root.as_os_str().is_empty() {
        return None;
    }
    unique_app_id_for_exe(&load(steam_root, account_id), exe)
}

/// Supported raster image extensions for Aurora-managed custom shortcut covers.
/// Stored strictly in Aurora's local metadata; Steam's `shortcuts.vdf` is never mutated.
pub const CUSTOM_COVER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];

/// Validate a user-supplied custom cover image path for a non-Steam shortcut.
///
/// - Empty or whitespace-only input returns `Ok(None)` (clears the custom cover).
/// - Balanced outer double quotes (e.g. from "Copy as path") are stripped.
/// - Rejects control characters, relative paths, `..` traversal segments,
///   unsupported extensions, and missing or non-file targets.
pub fn validate_cover_path(raw: &str) -> Result<Option<PathBuf>, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("Invalid cover image path.");
    }
    let cleaned = unquote(raw);
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(cleaned);
    if !path.is_absolute() {
        return Err("Cover image path must be an absolute file path.");
    }
    #[cfg(windows)]
    if !matches!(path.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err("Cover image path must be on a local drive.");
    }
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("Cover image path must not contain parent directory traversal.");
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| CUSTOM_COVER_EXTENSIONS.iter().any(|allowed| allowed.eq_ignore_ascii_case(e)));
    if !ext_ok {
        return Err("Unsupported cover image format. Choose a PNG, JPG, WebP, BMP, or GIF file.");
    }
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(Some(path)),
        Ok(_) => Err("Cover image path must point to an image file."),
        Err(_) => Err("Cover image file not found."),
    }
}

/// Convert a validated local image path to a `file://` URI suitable for UI cover loading.
fn path_to_file_url(path: &Path) -> String {
    // Backslashes are ordinary filename bytes on Unix, not path separators.
    #[cfg(windows)]
    let raw = path.to_string_lossy().replace('\\', "/");
    #[cfg(not(windows))]
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    let raw = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    if !raw.starts_with('/') {
        encoded.push('/');
    }
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                encoded.push(*byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

/// Resolve a stored custom cover path to a `file://` URL if the path is still
/// valid and the image file exists on disk. Returns `None` as a safe fallback
/// when unset, invalid, or missing.
pub fn resolve_cover_url(stored: Option<&str>) -> Option<String> {
    let path = validate_cover_path(stored?).ok()??;
    Some(path_to_file_url(&path))
}

#[cfg(test)]
mod tests {
    #[test]
    fn validated_desktop_profile_keys_preserve_argument_boundaries_and_plugin() {
        use super::plugin_fields::{desktop_profile_key as key, validate_launch_options};
        let args = r#"--title "中文 游戏""#;
        assert_eq!(validate_launch_options(args).as_deref(), Some(args));
        let row = key("Armada Store", "sample.desktop", args);
        assert_eq!(row, key("Armada Store", "/test/.local/share/applications/sample.desktop", args));
        assert_ne!(row, key("Armada Store", "sample.desktop", "--title 中文 游戏"));
        assert_ne!(key("Armada Store", "sample.desktop", "--title"), key("Armada Store", "sample.desktop", r#"--title """#));
        assert_ne!(row, key("Armada Store", "other.desktop", args));
        assert_ne!(row, key("Armada Emulation", "sample.desktop", args));
        assert!(key("Armada Store", "", args).is_none());
    }
    /// A `shortcuts.vdf` the way Steam writes it.
    fn sample() -> Vec<u8> {
        let mut v = Vec::new();
        let obj = |v: &mut Vec<u8>, k: &str| {
            v.push(0x00);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
        };
        let s = |v: &mut Vec<u8>, k: &str, val: &str| {
            v.push(0x01);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(val.as_bytes());
            v.push(0);
        };
        let i = |v: &mut Vec<u8>, k: &str, val: i32| {
            v.push(0x02);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(&val.to_le_bytes());
        };
        obj(&mut v, "shortcuts");
        obj(&mut v, "0");
        i(&mut v, "appid", -1_234_567_890);
        s(&mut v, "AppName", "Heroic Game");
        s(&mut v, "Exe", "\"/opt/heroic/game.exe\"");
        s(&mut v, "StartDir", "\"/opt/heroic/\"");
        s(&mut v, "icon", "");
        s(&mut v, "LaunchOptions", "-windowed");
        i(&mut v, "IsHidden", 0);
        obj(&mut v, "tags");
        v.push(0x08);
        v.push(0x08);
        obj(&mut v, "1");
        s(&mut v, "appname", "Old Style");
        s(&mut v, "exe", "\"C:\\Games\\old.exe\"");
        i(&mut v, "IsHidden", 1);
        v.push(0x08);
        obj(&mut v, "2");
        s(&mut v, "AppName", "No program");
        v.push(0x08);
        v.push(0x08);
        v.push(0x08);
        v
    }

    #[test]
    fn reads_steams_shortcuts() {
        let list = super::parse(&sample());
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Heroic Game");
        assert_eq!(list[0].exe, "/opt/heroic/game.exe");
        assert_eq!(list[0].start_dir, "/opt/heroic/");
        assert_eq!(list[0].launch_options, "-windowed");
        assert_eq!(list[0].app_id, (-1_234_567_890i32) as u32);
        assert!(!list[0].hidden);
        assert_eq!(list[1].name, "Old Style");
        assert_eq!(list[1].exe, "C:\\Games\\old.exe");
        assert!(list[1].hidden);
    }

    #[cfg(unix)]
    #[test]
    fn unix_cover_uri_keeps_literal_backslashes_as_filename_bytes() {
        assert_eq!(super::path_to_file_url(std::path::Path::new(r"/covers/a\b.png")),
                   "file:///covers/a%5Cb.png");
    }

    /// This PC's real Steam list: `cargo test -p local real_shortcuts -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_shortcuts() {
        let root = crate::find_steam_root().expect("Steam installed");
        let list = super::load(&root, None);
        println!("{} non-Steam games in Steam", list.len());
        for s in &list {
            assert!(!s.exe.is_empty() && !s.exe.starts_with('"'), "{s:?}");
        }
    }

    #[test]
    fn display_names_drop_program_extensions() {
        let s = |name: &str, exe: &str| super::Shortcut { name: name.into(), exe: exe.into(), ..Default::default() };
        assert_eq!(s("KSP_x64.exe", "/g/KSP_x64.exe").display_name(), "KSP_x64");
        assert_eq!(s("Heroic Game", "/g/x").display_name(), "Heroic Game");
        assert_eq!(s("", "/g/Run.sh").display_name(), "Run");
        assert_eq!(s("v1.2", "/g/x").display_name(), "v1.2");
    }

    #[test]
    fn malformed_ids_do_not_alias_another_profile() {
        for (id, expected) in [("-1", u32::MAX), ("4294967295", u32::MAX), ("4294967338", 0), ("-4294967254", 0)] {
            let mut data = b"\x00shortcuts\x00\x000\x00\x01Exe\x00/game\x00\x01appid\x00".to_vec();
            data.extend_from_slice(id.as_bytes());
            data.extend([0, 8, 8, 8]);
            assert_eq!(super::parse(&data)[0].app_id, expected);
        }
    }

    #[test]
    fn reload_keeps_same_named_user_other_plugin_and_unattributed_rows() {
        use super::{refresh_plugin_metadata, retain_after_plugin_removal, ShortcutOrigin::*};
        let plugin = |name: &str| Plugin { source_plugin: name.into(), desktop_entry: "same.desktop".into() };
        let mut rows = vec![("same", UserCreated), ("same", Unattributed), ("same", plugin("Store"))];
        let original = rows.clone();
        for _ in 0..2 {
            refresh_plugin_metadata(&mut rows, "Emulation", [
                ("same", plugin("Emulation")), ("wrong owner", plugin("Store")), ("missing", Unattributed),
            ]);
            assert_eq!(rows.len(), 4);
        }
        assert_eq!(retain_after_plugin_removal(&mut rows, "Emulation", |(_, origin)| origin.clone()), 1);
        assert_eq!(rows, original);
    }

    #[test]
    fn broken_files_give_nothing() {
        assert!(super::parse(b"\x00shortcuts\x00\x01").is_empty());
        assert!(super::parse(b"").is_empty());
        // A valid prefix must not allow an oversized buffer to be imported.
        let mut oversized = sample();
        oversized.resize(super::MAX_SHORTCUT_VDF_BYTES as usize + 1, 0);
        assert!(super::parse(&oversized).is_empty());
    }

    #[test]
    fn finds_app_id_for_exe() {
        let root = std::env::temp_dir().join(format!("sir-shortcuts-appid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = root.join("userdata").join("99").join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("shortcuts.vdf"), sample()).unwrap();

        let expected = (-1_234_567_890i32) as u32;
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("/opt/heroic/game.exe")), Some(expected));
        assert_eq!(super::app_id_for_exe(&root, None, std::path::Path::new("/opt/heroic/game.exe")), Some(expected));
        // Second entry has no appid (0), so it returns None.
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("C:\\Games\\old.exe")), None);
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("/missing.exe")), None);
        // Imports leave the synthetic input byte-for-byte unchanged.
        assert_eq!(std::fs::read(cfg.join("shortcuts.vdf")).unwrap(), sample());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_shortcut_identity_quotes_unicode_duplicates_and_owner_scoping() {
        let mut v = Vec::new();
        let obj = |v: &mut Vec<u8>, k: &str| {
            v.push(0x00);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
        };
        let s = |v: &mut Vec<u8>, k: &str, val: &str| {
            v.push(0x01);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(val.as_bytes());
            v.push(0);
        };
        let i = |v: &mut Vec<u8>, k: &str, val: i32| {
            v.push(0x02);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(&val.to_le_bytes());
        };

        obj(&mut v, "shortcuts");
        // 0: Standalone Chinese exe with spaces, quoted + inline arg + percent sign in LaunchOptions.
        obj(&mut v, "0");
        i(&mut v, "appid", 1001);
        s(&mut v, "AppName", "");
        s(&mut v, "Exe", "\"/games/我的游戏/黑神话 悟空.exe\" --profile \"中文\"");
        s(&mut v, "StartDir", "\"/games/我的游戏/\"");
        s(&mut v, "LaunchOptions", "PROTON_LOG=1 %command%");
        v.push(0x08);
        // 1: Exact duplicate of 0 (trailing slash difference only) -> collapsed, preserves id 1001.
        obj(&mut v, "1");
        i(&mut v, "appid", 1001);
        s(&mut v, "Exe", "\"/games/我的游戏/黑神话 悟空.exe\" --profile \"中文\"");
        s(&mut v, "StartDir", "\"/games/我的游戏\"");
        s(&mut v, "LaunchOptions", "PROTON_LOG=1 %command%");
        v.push(0x08);
        // 2 & 3: Distinct standalone Chinese games sharing duplicate appid 2002 -> both kept, ids cleared to 0.
        obj(&mut v, "2");
        i(&mut v, "appid", 2002);
        s(&mut v, "AppName", "仙剑奇侠传");
        s(&mut v, "Exe", "/games/中文目录/仙剑 奇侠传.sh");
        v.push(0x08);
        obj(&mut v, "3");
        i(&mut v, "appid", 2002);
        s(&mut v, "AppName", "");
        s(&mut v, "Exe", "\"C:\\游戏\\轩辕剑.exe\"");
        v.push(0x08);
        // 4 & 5: Shared launcher with two distinct profiles and distinct appids -> both kept, exe lookup ambiguous.
        obj(&mut v, "4");
        i(&mut v, "appid", 3001);
        s(&mut v, "AppName", "Profile A");
        s(&mut v, "Exe", "\"/usr/bin/flatpak\" run com.example.A");
        v.push(0x08);
        obj(&mut v, "5");
        i(&mut v, "appid", 3002);
        s(&mut v, "AppName", "Profile B");
        s(&mut v, "Exe", "\"/usr/bin/flatpak\" run com.example.B");
        v.push(0x08);
        v.push(0x08);
        v.push(0x08);

        let list = super::parse(&v);
        assert_eq!(list.len(), 5);
        assert_eq!(list[0].exe, "/games/我的游戏/黑神话 悟空.exe");
        assert_eq!(list[0].launch_options, "PROTON_LOG=1 %command% --profile \"中文\"");
        assert_eq!(list[0].display_name(), "黑神话 悟空");
        assert_eq!(list[0].app_id, 1001);

        assert_eq!(list[1].name, "仙剑奇侠传");
        assert_eq!(list[1].exe, "/games/中文目录/仙剑 奇侠传.sh");
        assert_eq!(list[1].app_id, 0);
        assert_eq!(list[2].exe, "C:\\游戏\\轩辕剑.exe");
        assert_eq!(list[2].display_name(), "轩辕剑");
        assert_eq!(list[2].app_id, 0);

        assert_eq!(list[3].exe, "/usr/bin/flatpak");
        assert_eq!(list[3].launch_options, "run com.example.A");
        assert_eq!(list[3].app_id, 3001);
        assert_eq!(list[4].app_id, 3002);

        // Unique standalone Chinese exe resolves cleanly; colliding or shared-launcher exes return None.
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/games/我的游戏/黑神话 悟空.exe")), Some(1001));
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/games/中文目录/仙剑 奇侠传.sh")), None);
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/usr/bin/flatpak")), None);

        // Owner scoping (pure in-memory): missing explicit account never falls back to another account; id 0 rejected.
        let ud = std::path::Path::new("/steam/userdata");
        let f99 = ud.join("99").join("config").join("shortcuts.vdf");
        let f42 = ud.join("42").join("config").join("shortcuts.vdf");
        let dirs = |_: &std::path::Path| vec![ud.join("0"), ud.join("99.bak"), ud.join("99"), ud.join("42")];
        assert_eq!(super::select_files(ud, Some(42), |p| p == f99, dirs), Vec::<std::path::PathBuf>::new());
        assert_eq!(super::select_files(ud, Some(0), |p| p == f99, dirs), Vec::<std::path::PathBuf>::new());
        assert_eq!(super::select_files(ud, Some(99), |p| p == f99, dirs), vec![f99.clone()]);
        assert_eq!(super::select_files(ud, None, |p| p == f99 || p == f42, dirs), vec![f42, f99]);
    }

    #[test]
    fn merge_inline_arguments_matches_wrapper_words_and_preserves_explicit_language() {
        let inline = r#"run "app name""#;
        for marker in ["%command%", "%COMMAND%", "'%Command%'", "\"%command%\""] {
            let options = format!("env X=1 {marker} --lang=\"zh-CN\" --scale=100%");
            let expected = format!("env X=1 {marker} {inline} --lang=\"zh-CN\" --scale=100%");
            assert_eq!(super::merge_launch_options(inline, &options), Some(expected));
        }
        for literal in [r#"--hint="%command%" --fmt=100%"#, "'a %command% b' %%command%% %command%2"] {
            assert_eq!(super::merge_launch_options(inline, literal), Some(format!("{inline} {literal}")));
        }
        assert!(super::merge_launch_options("--flag %COMMAND%", "--lang=de").is_none());
        assert!(super::split_exe("\"/games/not closed").is_none());
        assert!(super::split_exe("\"/games/run\"suffix").is_none());
    }

    #[test]
    fn w31_path_delimiters_and_malformed_plain_options() {
        assert_eq!(super::split_exe(r#"'D:\游戏 库\A "B".exe' --slot '一 二'"#),
                   Some((r#"D:\游戏 库\A "B".exe"#, "--slot '一 二'")));
        assert_eq!(super::unquote(r#"'/mnt/资料 "A"'"#), r#"/mnt/资料 "A""#);
        assert_ne!(super::dedup_key("/x/end\"", "", ""), super::dedup_key("/x/end", "", ""));
        assert!(super::merge_launch_options("", "--slot 'unfinished").is_none());
        assert_eq!(super::merge_launch_options("", "--slot ''").as_deref(), Some("--slot ''"));
    }

    #[test]
    fn cleared_shortcut_ids_do_not_duplicate_an_existing_profile() {
        let row = |app_id, args: &str, hidden| super::Shortcut {
            name: "Demo".into(), exe: "/mock/launcher".into(), start_dir: "/mock/games".into(),
            launch_options: args.into(), app_id, hidden, ..Default::default()
        };
        for mut entries in [
            vec![row(44, "one", false), row(44, "two", false), row(0, "one", true)],
            vec![row(0, "one", true), row(44, "two", false), row(44, "one", false)],
        ] {
            entries.push(row(55, "one", false));
            let rows = super::normalize_shortcuts(entries);
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().any(|s| s.app_id == 55 && !s.hidden));
            assert!(rows.iter().any(|s| s.app_id == 0 && s.launch_options == "one" && s.hidden));
            assert!(rows.iter().any(|s| s.app_id == 0 && s.launch_options == "two" && !s.hidden));
            assert_eq!(super::normalize_shortcuts(rows.clone()), rows);
        }
    }

    #[test]
    fn duplicate_metadata_never_grants_visibility_or_infers_an_id() {
        let missing = super::Shortcut { exe: "/bin/game".into(), hidden: true, ..Default::default() };
        let known = super::Shortcut { app_id: 123, name: "Game".into(), hidden: false, ..missing.clone() };
        let hidden = super::Shortcut { hidden: true, ..known.clone() };
        for input in [
            vec![missing.clone(), known.clone(), hidden.clone()],
            vec![hidden, known, missing],
        ] {
            let list = super::normalize_shortcuts(input);
            assert_eq!(list.len(), 2);
            assert!(list.iter().all(|s| s.hidden));
            assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/bin/game")), None);
        }
        assert_ne!(super::norm_dir("/games/path\\"), super::norm_dir("/games/path"));
        assert_ne!(super::norm_dir("C:/"), super::norm_dir("C:"));
    }

    #[test]
    fn chinese_spaces_and_nested_quotes_preserve_exe_cwd_args_and_cover_without_mutating_vdf() {
        use sha2::{Digest, Sha256};

        let encode = |entries: &[(&str, &str, &str, &str, &str, i32)]| -> Vec<u8> {
            let mut v = Vec::new();
            let obj = |v: &mut Vec<u8>, k: &str| {
                v.push(0x00);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
            };
            let s = |v: &mut Vec<u8>, k: &str, val: &str| {
                v.push(0x01);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(val.as_bytes());
                v.push(0);
            };
            let i = |v: &mut Vec<u8>, k: &str, val: i32| {
                v.push(0x02);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(&val.to_le_bytes());
            };
            obj(&mut v, "shortcuts");
            for (idx, &(name, exe, start_dir, opts, icon, app_id)) in entries.iter().enumerate() {
                obj(&mut v, &idx.to_string());
                i(&mut v, "appid", app_id);
                s(&mut v, "AppName", name);
                s(&mut v, "Exe", exe);
                s(&mut v, "StartDir", start_dir);
                s(&mut v, "LaunchOptions", opts);
                s(&mut v, "icon", icon);
                i(&mut v, "IsHidden", 0);
                v.push(0x08);
            }
            v.push(0x08);
            v.push(0x08);
            v
        };

        // Unclosed quote after %command% must be rejected fail-closed.
        assert!(super::merge_launch_options("--inline", r#"ENV=1 %command% --title "unclosed"#).is_none());

        let bytes_a = encode(&[(
            "空之轨迹 'FC'",
            r#""/games/我的 游戏/花生 'SP'/启动器.sh" --chapter "空之轨迹 '第一章'""#,
            r#""/games/我的 游戏/花生 'SP'/工作 目录""#,
            r#"LANG="zh_CN.UTF-8" %command% --save '存档 1'"#,
            r#""/covers/我的 游戏/花生 '封面'.png""#,
            5001,
        )]);
        let bytes_b = encode(&[(
            "B 账号游戏",
            r#""/games/b/run.sh""#,
            r#""/games/b""#,
            "--b-flag",
            r#""/covers/b.png""#,
            6002,
        )]);

        let root = std::env::temp_dir().join(format!("aurora-shortcuts-l05-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let vdf_a = root.join("userdata").join("101").join("config").join("shortcuts.vdf");
        let vdf_b = root.join("userdata").join("202").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vdf_b.parent().unwrap()).unwrap();
        std::fs::write(&vdf_a, &bytes_a).unwrap();
        std::fs::write(&vdf_b, &bytes_b).unwrap();
        let hash_a = Sha256::digest(&bytes_a).to_vec();
        let hash_b = Sha256::digest(&bytes_b).to_vec();

        let list_a = super::load(&root, Some(101));
        assert_eq!(list_a.len(), 1);
        assert_eq!(list_a[0].name, "空之轨迹 'FC'");
        assert_eq!(list_a[0].exe, "/games/我的 游戏/花生 'SP'/启动器.sh");
        assert_eq!(list_a[0].start_dir, "/games/我的 游戏/花生 'SP'/工作 目录");
        assert_eq!(
            list_a[0].launch_options,
            r#"LANG="zh_CN.UTF-8" %command% --chapter "空之轨迹 '第一章'" --save '存档 1'"#
        );
        assert_eq!(list_a[0].icon, "/covers/我的 游戏/花生 '封面'.png");
        assert_eq!(list_a[0].app_id, 5001);
        assert_eq!(
            super::app_id_for_exe(&root, Some(101), std::path::Path::new("/games/我的 游戏/花生 'SP'/启动器.sh")),
            Some(5001)
        );
        assert_eq!(
            super::app_id_for_exe(&root, Some(202), std::path::Path::new("/games/我的 游戏/花生 'SP'/启动器.sh")),
            None
        );

        let list_b = super::load(&root, Some(202));
        assert_eq!(list_b.len(), 1);
        assert_eq!(list_b[0].name, "B 账号游戏");
        assert!(super::load(&root, Some(0)).is_empty());

        // Steam's original shortcuts.vdf files remain byte-identical and SHA-256 identical.
        let disk_a = std::fs::read(&vdf_a).unwrap();
        let disk_b = std::fs::read(&vdf_b).unwrap();
        assert_eq!(disk_a, bytes_a);
        assert_eq!(disk_b, bytes_b);
        assert_eq!(Sha256::digest(&disk_a).as_slice(), hash_a.as_slice());
        assert_eq!(Sha256::digest(&disk_b).as_slice(), hash_b.as_slice());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dedup_key_distinguishes_same_exe_with_different_args_and_normalizes_whitespace() {
        assert_eq!(
            super::normalize_launch_options("  --profile   alpha\t--fullscreen  "),
            "--profile alpha --fullscreen"
        );
        // Spaces inside quotes are preserved verbatim.
        assert_ne!(
            super::normalize_launch_options(r#"--title "My  Game""#),
            super::normalize_launch_options(r#"--title "My Game""#)
        );

        let a = super::Shortcut {
            name: "Launcher A".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms/".into(),
            launch_options: "-L core_a.so  rom1.sfc".into(),
            app_id: 0,
            ..Default::default()
        };
        let a_dup = super::Shortcut {
            name: "Launcher A".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms".into(),
            launch_options: "  -L   core_a.so rom1.sfc  ".into(),
            app_id: 0,
            ..Default::default()
        };
        let b = super::Shortcut {
            name: "Launcher B".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms".into(),
            launch_options: "-L core_b.so rom2.sfc".into(),
            app_id: 0,
            ..Default::default()
        };

        assert_eq!(a.dedup_key(), a_dup.dedup_key());
        assert_ne!(a.dedup_key(), b.dedup_key());

        let normalized = super::normalize_shortcuts(vec![a, a_dup, b]);
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0].name, "Launcher A");
        assert_eq!(normalized[1].name, "Launcher B");
    }

    #[test]
    fn l05_08_custom_cover_validation_fallback_and_clearing() {
        let dir = std::env::temp_dir().join(format!("aurora-cover-l0508-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cover = dir.join("自定义 封面 #1.png");
        std::fs::write(&cover, b"\x89PNG\r\n\x1a\n").unwrap();
        let bad_ext = dir.join("notes.txt");
        std::fs::write(&bad_ext, b"hello").unwrap();

        // Empty / whitespace clears the custom cover.
        assert_eq!(super::validate_cover_path("").unwrap(), None);
        assert_eq!(super::validate_cover_path("   ").unwrap(), None);
        assert_eq!(super::resolve_cover_url(None), None);
        assert_eq!(super::resolve_cover_url(Some("")), None);

        // Quoted valid path is normalized and resolves to a file:// URL.
        let quoted = format!("\"{}\"", cover.display());
        assert_eq!(super::validate_cover_path(&quoted).unwrap(), Some(cover.clone()));
        let url = super::resolve_cover_url(Some(&quoted)).expect("valid cover URL");
        assert!(url.starts_with("file:///"), "expected file:/// URL, got {url}");
        assert!(url.contains("%20") && url.contains("%23"), "spaces and # must be percent-encoded: {url}");

        // Rejects relative paths, parent traversal, control chars, unsupported extensions, and directories.
        assert!(super::validate_cover_path("relative/cover.png").is_err());
        assert!(super::validate_cover_path(&format!("{}/../cover.png", dir.display())).is_err());
        assert!(super::validate_cover_path(&format!("{}\0.png", cover.display())).is_err());
        assert!(super::validate_cover_path(&bad_ext.to_string_lossy()).is_err());
        assert!(super::validate_cover_path(&dir.to_string_lossy()).is_err());

        // Missing file fails validation and falls back cleanly to None in resolve_cover_url.
        std::fs::remove_file(&cover).unwrap();
        assert!(super::validate_cover_path(&cover.to_string_lossy()).is_err());
        assert_eq!(super::resolve_cover_url(Some(&cover.to_string_lossy())), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugin_launch_options_accept_steam_command_in_default_mode_and_preserve_strict_and_safety_guards() {
        use super::plugin_fields::{
            strict_consent_enabled, strict_consent_from_setting, validate_launch_options,
            validate_launch_options_for_mode, validate_launch_options_strict,
        };
        use std::ffi::OsStr;

        // Consent mode parsing matches AURORA_DECKY_STRICT_CONSENT contract.
        assert!(!strict_consent_from_setting(None));
        assert!(!strict_consent_from_setting(Some(OsStr::new("0"))));
        assert!(!strict_consent_from_setting(Some(OsStr::new("false"))));
        assert!(strict_consent_from_setting(Some(OsStr::new("1"))));
        assert!(strict_consent_from_setting(Some(OsStr::new("true"))));

        // Valid Steam-standard %command% forms are accepted in default Steam-parity mode
        // and rejected in strict-consent mode.
        for valid_steam in [
            "PROTON_LOG=1 %command%",
            "%command% --fullscreen",
            r#"wrapper %command% "/path/to/rom""#,
            r#"/usr/libexec/armada/armada-game-launch %command% -L /home/deck/cores/snes.so "/home/deck/roms/Sonic & Knuckles.md""#,
            "%COMMAND%",
            "\"%command%\"",
            "'%Command%'",
            "STEAM_DIR=/home/deck/.local/share/Steam %command% --store steam",
        ] {
            assert_eq!(
                validate_launch_options_for_mode(valid_steam, false).as_deref(),
                Some(valid_steam),
                "expected default mode to accept: {valid_steam:?}"
            );
            assert!(
                validate_launch_options_strict(valid_steam).is_none(),
                "expected strict mode to reject: {valid_steam:?}"
            );
            let env_result = validate_launch_options(valid_steam);
            if strict_consent_enabled() {
                assert!(env_result.is_none(), "expected env-strict reject: {valid_steam:?}");
            } else {
                assert_eq!(env_result.as_deref(), Some(valid_steam));
            }
        }

        // Real safety guards stay active in BOTH default and strict modes.
        for unsafe_opts in [
            // Embedded non-token %command% tricks
            "--opt=%command%",
            "foo%COMMAND%bar",
            "\"pre%command%post\"",
            "/home/deck/%command%",
            "/home/deck/%command%.png",
            "\"a %command% b\"",
            "%%command%%",
            "%command%2",
            // Duplicate standalone %command%
            "%command% %command%",
            "PROTON_LOG=1 %command% --arg %COMMAND%",
            // Steam wrapper recursion
            "steam %command%",
            "/usr/bin/steam %command%",
            "FOO=1 steam.sh %command%",
            "mangohud /usr/bin/steamwebhelper %command%",
            "/usr/bin/steamhost %command%",
            "env STEAM_COMPAT=1 steam-jupiter %command%",
            "steam.exe %command%",
            "\"steam\" %command%",
            // Shell injection, controls, NUL, traversal, unclosed quotes
            "PROTON_LOG=1 %command%; id",
            "PROTON_LOG=1 %command% | cat",
            "$(id) %command%",
            "`id` %command%",
            "FOO=1\\n %command%",
            "FOO=1\0%command%",
            "FOO=1\n%command%",
            "FOO=1\u{202e}%command%",
            "../wrapper %command%",
            "wrapper %command% --rom ../../etc/passwd",
            "wrapper %command% \"unclosed",
        ] {
            assert!(
                validate_launch_options_for_mode(unsafe_opts, false).is_none(),
                "expected default mode to reject unsafe launch options: {unsafe_opts:?}"
            );
            assert!(
                validate_launch_options_strict(unsafe_opts).is_none(),
                "expected strict mode to reject unsafe launch options: {unsafe_opts:?}"
            );
        }
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    #[test]
    fn plugin_shortcut_store_reloads_steam_command_in_default_mode_and_rejects_in_strict_mode() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "aurora-plugin-shortcuts-cmd-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("decky-shortcuts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let owner = 42u64;
        let tag = super::plugin_shortcut_owner_tag(owner);
        let launch_options = r#"wrapper %command% "/home/deck/roms/Super Mario.sfc""#;
        let payload = serde_json::json!({
            "format": 1,
            "owner_tag": tag,
            "records": [{
                "appid": 0x8000_0042u32,
                "plugin": "Armada Emulation",
                "source_plugin": "Armada Emulation",
                "name": "Super Mario World",
                "exe": "/usr/bin/flatpak",
                "start_dir": "/home/deck/Emulation",
                "launch_options": launch_options,
                "icon": "",
                "desktop_entry": ""
            }]
        });
        let file = dir.join(format!("{tag}.json"));
        std::fs::write(&file, serde_json::to_vec(&payload).unwrap()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let loaded = super::try_load_plugin_shortcuts_for_mode(&root, owner, Some(&root), false).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0.launch_options, launch_options);
        assert_eq!(loaded[0].0.app_id, 0x8000_0042u32);
        assert!(loaded[0].1.owned_by("Armada Emulation"));

        // Strict-consent mode continues to fail closed on %command%.
        assert!(super::try_load_plugin_shortcuts_for_mode(&root, owner, Some(&root), true).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wine_cellar_emulation_store_command_shortcuts_roundtrip_losslessly_across_binary_vdf_and_plugin_validator() {
        use sha2::{Digest, Sha256};
        use super::plugin_fields::{validate_launch_options_for_mode, validate_launch_options_strict};

        fn encode_binary_shortcuts(rows: &[(&str, &str, &str, &str, &str, i32, &[&str])]) -> Vec<u8> {
            let mut v = Vec::new();
            let obj = |v: &mut Vec<u8>, k: &str| {
                v.push(0x00);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
            };
            let s = |v: &mut Vec<u8>, k: &str, val: &str| {
                v.push(0x01);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(val.as_bytes());
                v.push(0);
            };
            let i = |v: &mut Vec<u8>, k: &str, val: i32| {
                v.push(0x02);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(&val.to_le_bytes());
            };
            obj(&mut v, "shortcuts");
            for (idx, &(name, exe, start_dir, opts, icon, app_id, tags)) in rows.iter().enumerate() {
                obj(&mut v, &idx.to_string());
                i(&mut v, "appid", app_id);
                s(&mut v, "AppName", name);
                s(&mut v, "Exe", exe);
                s(&mut v, "StartDir", start_dir);
                s(&mut v, "icon", icon);
                s(&mut v, "ShortcutPath", "");
                s(&mut v, "LaunchOptions", opts);
                i(&mut v, "IsHidden", 0);
                i(&mut v, "AllowDesktopConfig", 1);
                i(&mut v, "AllowOverlay", 1);
                i(&mut v, "OpenVR", 0);
                i(&mut v, "LastPlayTime", 1_700_000_000);
                obj(&mut v, "tags");
                for (ti, tag) in tags.iter().enumerate() {
                    s(&mut v, &ti.to_string(), tag);
                }
                v.push(0x08); // end tags
                v.push(0x08); // end entry
            }
            v.push(0x08); // end shortcuts
            v.push(0x08); // end root
            v
        }

        let wine_opts = r#"WINEPREFIX="/home/armada/.local/share/wine-cellar/prefixes/Trails in the Sky (FC)" WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" DXVK_HUD=fps /usr/libexec/armada/armada-game-launch %command% --lang="zh-CN" --save '/home/armada/Saves/Slot 1 [Main].sav'"#;
        let emu_inline = r#"run org.libretro.RetroArch -L "/home/armada/cores/bsnes_libretro.so" "/home/armada/Emulation/roms/snes/Super Mario World (USA) & Yoshi's Island [Rev 1].sfc""#;
        let emu_opts = r#"ENABLE_GAMESCOPE_WSI=1 MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% --fullscreen"#;
        let emu_expected = format!(
            r#"ENABLE_GAMESCOPE_WSI=1 MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% {emu_inline} --fullscreen"#
        );
        let store_opts = r#"PROTON_LOG=1 SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0 "/home/armada/My Wrappers/store-launch.sh" --store "GOG & Epic" %COMMAND% --profile '玩家 1 (手柄)' --game-dir "/home/armada/Games/Baldur's Gate 3""#;

        let initial_rows = [
            (
                "Trails in the Sky (Wine Cellar)",
                r#""/home/armada/Wine Cellar/Launcher (ARM64).sh""#,
                r#""/home/armada/Wine Cellar/""#,
                wine_opts,
                r#""/home/armada/icons/trails.png""#,
                -2_147_483_582i32, // 0x8000_0042
                &["Wine Cellar", "JRPG"][..],
            ),
            (
                "Super Mario World (SNES)",
                &format!(r#""/usr/bin/flatpak" {emu_inline}"#),
                r#""/home/armada/Emulation""#,
                emu_opts,
                r#""/home/armada/icons/smw.png""#,
                -2_147_483_581i32, // 0x8000_0043
                &["Armada Emulation", "SNES"][..],
            ),
            (
                "Baldur's Gate 3 (Store)",
                r#""/home/armada/Games/Baldur's Gate 3/start.sh""#,
                r#""/home/armada/Games/Baldur's Gate 3""#,
                store_opts,
                r#""/home/armada/icons/bg3.webp""#,
                -1_234_567_890i32, // 0xB669_FD2E
                &["Armada Store", "GOG"][..],
            ),
        ];

        let raw_bytes = encode_binary_shortcuts(&initial_rows);
        let expected_sha = Sha256::digest(&raw_bytes).to_vec();

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-shortcuts-w90-rt-{}-{nonce}", std::process::id()));
        let vdf_path = root.join("userdata").join("42").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        std::fs::write(&vdf_path, &raw_bytes).unwrap();

        let loaded = super::load(&root, Some(42));
        assert_eq!(loaded.len(), 3);

        assert_eq!(loaded[0].exe, "/home/armada/Wine Cellar/Launcher (ARM64).sh");
        assert_eq!(loaded[0].start_dir, "/home/armada/Wine Cellar/");
        assert_eq!(loaded[0].launch_options, wine_opts);
        assert_eq!(loaded[0].app_id, 0x8000_0042);

        assert_eq!(loaded[1].exe, "/usr/bin/flatpak");
        assert_eq!(loaded[1].start_dir, "/home/armada/Emulation");
        assert_eq!(loaded[1].launch_options, emu_expected);
        assert_eq!(loaded[1].app_id, 0x8000_0043);

        assert_eq!(loaded[2].exe, "/home/armada/Games/Baldur's Gate 3/start.sh");
        assert_eq!(loaded[2].start_dir, "/home/armada/Games/Baldur's Gate 3");
        assert_eq!(loaded[2].launch_options, store_opts);
        assert_eq!(loaded[2].app_id, (-1_234_567_890i32) as u32);

        // Lossless re-encode -> re-parse round-trip produces identical Shortcut records & dedup_keys.
        let quoted_exes: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.exe)).collect();
        let quoted_dirs: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.start_dir)).collect();
        let quoted_icons: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.icon)).collect();
        let reencoded_rows: Vec<_> = loaded
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                (
                    s.name.as_str(),
                    quoted_exes[idx].as_str(),
                    quoted_dirs[idx].as_str(),
                    s.launch_options.as_str(),
                    quoted_icons[idx].as_str(),
                    s.app_id as i32,
                    &[][..],
                )
            })
            .collect();
        let roundtripped = super::parse(&encode_binary_shortcuts(&reencoded_rows));
        assert_eq!(roundtripped, loaded);
        for (a, b) in loaded.iter().zip(roundtripped.iter()) {
            assert_eq!(a.dedup_key(), b.dedup_key());
            assert!(a.same_import(b));
        }

        // All three Wine Cellar / Emulation / Store %command% launch option forms pass
        // default Steam-parity validation losslessly and stay blocked in strict-consent mode.
        for opts in [wine_opts, emu_expected.as_str(), store_opts] {
            assert_eq!(
                validate_launch_options_for_mode(opts, false).as_deref(),
                Some(opts),
                "default Steam-parity mode must losslessly accept: {opts}"
            );
            assert!(
                validate_launch_options_strict(opts).is_none(),
                "strict-consent mode must reject %command%: {opts}"
            );
        }

        // Steam's shortcuts.vdf on disk remains byte-for-byte & SHA-256 unchanged.
        let disk_after = std::fs::read(&vdf_path).unwrap();
        assert_eq!(disk_after, raw_bytes);
        assert_eq!(Sha256::digest(&disk_after).as_slice(), expected_sha.as_slice());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn binary_shortcuts_malformed_truncated_and_control_corrupted_records_fail_resiliently() {
        // Truncated/corrupt binary streams never panic and return empty.
        for bad in [
            b"\x00shortcuts\x00\x000\x00\x01Exe\x00/game\x00".as_slice(), // missing closing 0x08s
            b"\x00shortcuts\x00\x000\x00\x02appid\x00\x01\x02",            // truncated int32
            b"\x00shortcuts\x00\x7fbadtype\x00",                           // invalid KeyValues type byte
            b"\x00other_root\x00\x08\x08",                                 // missing shortcuts root
        ] {
            assert!(super::parse(bad).is_empty(), "expected empty parse for malformed binary VDF");
        }

        // A single control-char corrupted record is skipped while valid sibling records survive.
        let mut mixed = Vec::new();
        mixed.extend_from_slice(b"\x00shortcuts\x00");
        // Entry 0: corrupted LaunchOptions containing newline injection
        mixed.extend_from_slice(b"\x000\x00");
        mixed.extend_from_slice(b"\x01AppName\x00Bad\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/bad.sh\"\x00");
        mixed.extend_from_slice(b"\x01LaunchOptions\x00PROTON_LOG=1 %command%\nrm -rf /\x00");
        mixed.push(0x08);
        // Entry 1: corrupted Exe containing control byte
        mixed.extend_from_slice(b"\x001\x00");
        mixed.extend_from_slice(b"\x01AppName\x00BadExe\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/bad\r.sh\"\x00");
        mixed.push(0x08);
        // Entry 2: valid Wine Cellar shortcut with tab separator in LaunchOptions
        mixed.extend_from_slice(b"\x002\x00");
        mixed.extend_from_slice(b"\x01AppName\x00Good Wine\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/wine/run.sh\"\x00");
        mixed.extend_from_slice(b"\x01StartDir\x00\"/opt/wine\"\x00");
        mixed.extend_from_slice(b"\x01LaunchOptions\x00PROTON_LOG=1\t%command% --fullscreen\x00");
        mixed.extend_from_slice(&[0x08, 0x08, 0x08]);

        let parsed = super::parse(&mixed);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "Good Wine");
        assert_eq!(parsed[0].launch_options, "PROTON_LOG=1\t%command% --fullscreen");
    }
}
