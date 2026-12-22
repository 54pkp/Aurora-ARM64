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
    if !file.metadata().ok()?.is_file() { return None; }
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
    s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(s).to_string()
}

/// Keep unquoted paths intact. Only an explicitly closed quote followed by
/// whitespace can delimit inline arguments. Do not repair malformed targets.
fn split_exe(raw: &str) -> Option<(&str, &str)> {
    let s = raw.trim();
    let Some(after) = s.strip_prefix('"') else {
        return (!s.is_empty()).then_some((s, ""));
    };
    let (path, rest) = after.split_once('"')?;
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
    let exe = exe.trim().trim_matches('"').to_owned();
    let start_dir = norm_dir(start_dir.trim().trim_matches('"')).to_owned();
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
    if inline.is_empty() {
        return Some(options.to_string());
    }
    // A placeholder from Exe would turn its arguments into a wrapper command.
    if command_end(inline).ok()?.is_some() {
        return None;
    }
    match command_end(options).ok()? {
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
            let options = o.str("LaunchOptions").unwrap_or_default().trim();
            let start_dir = unquote(o.str("StartDir").unwrap_or_default());
            if start_dir.trim() != start_dir || start_dir.starts_with('"') || start_dir.ends_with('"') {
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
}
