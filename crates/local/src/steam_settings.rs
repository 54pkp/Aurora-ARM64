//! A few of Steam's own switches that live in `config/config.vdf`, read and
//! changed in place (Steam reads them at start; Valve's engine on the
//! headless host too).
//!
//! Edits touch one line only (or add it) and are checked by parsing the
//! result before it replaces the file. Steam must not be running: it
//! rewrites the file from memory.

use std::io::Read;
use std::path::{Path, PathBuf};

const STEAM: &[&str] = &["InstallConfigStore", "Software", "Valve", "Steam"];
const SHADERS: &[&str] = &["InstallConfigStore", "Software", "Valve", "Steam", "ShaderCacheManager"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// Settings > Downloads > Allow downloads during gameplay. With it on,
    /// the engine keeps starting and suspending game updates and shader
    /// downloads while a game runs.
    DownloadsDuringGameplay,
    /// Settings > Downloads > Shader Pre-Caching: download shaders other
    /// players' games compiled for the same GPU and driver.
    ShaderPreCaching,
    /// Settings > Downloads > Allow background processing of Vulkan shaders.
    ShaderBackgroundProcessing,
}

impl Setting {
    fn place(self) -> (&'static [&'static str], &'static str) {
        match self {
            Setting::DownloadsDuringGameplay => (STEAM, "AllowDownloadsDuringGameplay"),
            Setting::ShaderPreCaching => (SHADERS, "EnableShaderManagement"),
            Setting::ShaderBackgroundProcessing => (SHADERS, "EnableShaderBackgroundProcessing"),
        }
    }

    /// Steam's value when the key isn't in the file.
    fn default(self) -> bool {
        !matches!(self, Setting::DownloadsDuringGameplay)
    }
}

fn config(root: &Path) -> std::path::PathBuf {
    root.join("config").join("config.vdf")
}

pub(crate) fn decode_vdf_lossy_checked(bytes: &[u8]) -> Option<(String, bool)> {
    if bytes.is_empty() {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if rest.is_empty() || rest.contains(&0) {
            return None;
        }
        return match std::str::from_utf8(rest) {
            Ok(s) => Some((s.to_owned(), false)),
            Err(_) => Some((String::from_utf8_lossy(rest).into_owned(), true)),
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.is_empty() || rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        if units.contains(&0) {
            return None;
        }
        return match String::from_utf16(&units) {
            Ok(s) => Some((s, false)),
            Err(_) => Some((String::from_utf16_lossy(&units), true)),
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        if rest.is_empty() || rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        if units.contains(&0) {
            return None;
        }
        return match String::from_utf16(&units) {
            Ok(s) => Some((s, false)),
            Err(_) => Some((String::from_utf16_lossy(&units), true)),
        };
    }
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Some((s.to_owned(), false)),
        Err(_) => Some((String::from_utf8_lossy(bytes).into_owned(), true)),
    }
}

pub(crate) fn decode_vdf_lossy(bytes: &[u8]) -> Option<String> {
    decode_vdf_lossy_checked(bytes).map(|(text, _)| text)
}

fn parse_bool(raw: &str) -> Option<bool> {
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    if let Ok(n) = v.parse::<i64>() {
        return Some(n != 0);
    }
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on") {
        return Some(true);
    }
    if v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") {
        return Some(false);
    }
    None
}

fn get_from_str(text: &str, s: Setting) -> Option<bool> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = vdf::parse(body).ok()?;
    let (section, key) = s.place();
    let raw = doc.path(section).and_then(|sec| sec.str(key));
    Some(raw.and_then(parse_bool).unwrap_or_else(|| s.default()))
}

// A read-only import is not the writer's historical defaulting rule.
// Unknown or conflicting evidence must not replace a known UI preference.
// Ordered VDF objects retain duplicates; the general parser's first-match
// lookup cannot distinguish a unique key from a stale case-insensitive alias.
fn import_field<'a>(object: &'a vdf::Obj, name: &str) -> Option<Option<&'a vdf::Value>> {
    // A damaged direct key can stand in for a missing/duplicate spelling.
    // Unrelated lossy *values* and unrelated nested objects remain readable.
    if object.iter().any(|(key, _)| key.contains('\u{FFFD}')) {
        return None;
    }
    let mut rows = object.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name));
    let value = rows.next().map(|(_, value)| value);
    if rows.next().is_some() { return None; }
    Some(value)
}

fn import_bool(raw: &str) -> Option<bool> {
    let value = raw.trim();
    if value == "1" || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if value == "0" || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

/// Three install-wide preferences projected from one confirmed configuration.
/// Unavailable or ambiguous fields remain individually unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub downloads_during_gameplay: Option<bool>,
    pub shader_pre_caching: Option<bool>,
    pub shader_background_processing: Option<bool>,
}

impl Preferences {
    pub fn get(self, s: Setting) -> Option<bool> {
        match s {
            Setting::DownloadsDuringGameplay => self.downloads_during_gameplay,
            Setting::ShaderPreCaching => self.shader_pre_caching,
            Setting::ShaderBackgroundProcessing => self.shader_background_processing,
        }
    }
}

fn read_preference_field(parent: &vdf::Obj, setting: Setting) -> Option<bool> {
    let (_, key) = setting.place();
    match import_field(parent, key)? {
        Some(value) => import_bool(value.as_str()?),
        None => Some(setting.default()),
    }
}

fn project_preferences(doc: &vdf::Obj) -> Preferences {
    // Confirm the actual install-wide Steam object before using defaults.
    // Never fall back to another vendor, a userdata account, or any similarly
    // named branch when the install document is missing or ambiguous.
    let Some(steam) = STEAM.iter().try_fold(doc, |parent, name|
        import_field(parent, name)?.and_then(|v| v.as_obj())) else {
            return Preferences::default();
        };
    let downloads_during_gameplay = read_preference_field(steam, Setting::DownloadsDuringGameplay);
    let (shader_pre_caching, shader_background_processing) = match import_field(steam, "ShaderCacheManager") {
        // A genuinely absent shader subsection uses each setting's default.
        Some(None) => (Some(Setting::ShaderPreCaching.default()), Some(Setting::ShaderBackgroundProcessing.default())),
        // An ambiguous or non-object shader subsection cannot grant defaults.
        Some(Some(value)) => value.as_obj().map_or((None, None), |shaders| (
            read_preference_field(shaders, Setting::ShaderPreCaching),
            read_preference_field(shaders, Setting::ShaderBackgroundProcessing),
        )),
        None => (None, None),
    };
    Preferences { downloads_during_gameplay, shader_pre_caching, shader_background_processing }
}

fn preferences_from_bytes_with(
    bytes: &[u8],
    decode: impl FnOnce(&[u8]) -> Option<String>,
    parse_and_project: impl FnOnce(&str) -> Option<Preferences>,
) -> Preferences {
    let Some(text) = decode(bytes) else { return Preferences::default(); };
    let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
    parse_and_project(body).unwrap_or_default()
}

fn preferences_from_bytes(bytes: &[u8]) -> Preferences {
    preferences_from_bytes_with(bytes, decode_vdf_lossy, |text|
        vdf::parse(text).ok().map(|doc| project_preferences(&doc)))
}

#[cfg(test)]
fn get_from_bytes(bytes: &[u8], s: Setting) -> Option<bool> {
    preferences_from_bytes(bytes).get(s)
}

/// A stamp from an *opened, readable* configuration file. The identity plus
/// size and last-write/change times detect normal in-place writes and atomic
/// replacements. This is not a digest or a guarantee against deliberately
/// preserved/coarse metadata. Never use an unavailable stamp for reuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreferenceStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64, u32, u32, u32),
    #[cfg(windows)]
    windows: (u64, [u8; 16], i64, i64, i64, u32),
}

#[cfg(windows)]
fn windows_preference_stamp(file: &std::fs::File) -> Option<(u64, [u8; 16], i64, i64, i64, u32)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct FileIdInfo { volume: u64, file: [u8; 16] }
    #[repr(C)]
    struct FileBasicInfo {
        creation: i64, access: i64, write: i64, change: i64, attributes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(file: *mut c_void, class: i32,
            info: *mut c_void, size: u32) -> i32;
    }
    let mut id = FileIdInfo { volume: 0, file: [0; 16] };
    let mut basic = FileBasicInfo { creation: 0, access: 0, write: 0, change: 0, attributes: 0 };
    // SAFETY: live file handle and ABI-sized writable Win32 info structures.
    let id_ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(),
        18, std::ptr::from_mut(&mut id).cast(), std::mem::size_of::<FileIdInfo>() as u32) };
    let basic_ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(),
        0, std::ptr::from_mut(&mut basic).cast(), std::mem::size_of::<FileBasicInfo>() as u32) };
    if id_ok == 0 || basic_ok == 0 || id.file == [0; 16] || basic.change == 0 { return None; }
    Some((id.volume, id.file, basic.creation, basic.write, basic.change, basic.attributes))
}

fn preference_stamp(file: &std::fs::File, meta: &std::fs::Metadata) -> Option<PreferenceStamp> {
    if !meta.is_file() { return None; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.ino() == 0 { return None; }
        Some(PreferenceStamp { len: meta.len(), modified: meta.modified().ok()?,
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.mode(), meta.uid(), meta.gid()) })
    }
    #[cfg(windows)]
    {
        Some(PreferenceStamp { len: meta.len(), modified: meta.modified().ok()?,
            windows: windows_preference_stamp(file)? })
    }
    #[cfg(not(any(unix, windows)))]
    { None }
}

/// One logical read, owns a read-only file handle. Opening it on every
/// operation ensures revoked/unreadable files cannot use an old cache.
/// The root and handle are never cached by this type.
pub struct PreferenceRead {
    path: PathBuf,
    file: std::fs::File,
    stamp: Option<PreferenceStamp>,
}

impl PreferenceRead {
    fn open(path: PathBuf) -> Option<Self> {
        let file = std::fs::File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() { return None; }
        let stamp = preference_stamp(&file, &meta);
        Some(Self { path, file, stamp })
    }

    pub fn stamp(&self) -> Option<&PreferenceStamp> { self.stamp.as_ref() }

    /// Read/decode/parse once on a cache miss. If the named file or the
    /// opened object changed during the read, do not publish that snapshot.
    /// No stable stamp means a one-shot read only, never a cached receipt.
    pub fn read(mut self) -> Option<Preferences> {
        let mut bytes = Vec::new();
        self.file.read_to_end(&mut bytes).ok()?;
        if let Some(expected) = self.stamp.as_ref() {
            let after = preference_stamp(&self.file, &self.file.metadata().ok()?);
            if after.as_ref() != Some(expected) { return None; }
            let current = Self::open(self.path.clone())?;
            if !same_preference_generation(expected, after.as_ref(), current.stamp.as_ref()) { return None; }
        }
        Some(preferences_from_bytes(&bytes))
    }
}

fn same_preference_generation<S: PartialEq>(expected: &S, opened_after: Option<&S>, named_now: Option<&S>) -> bool {
    opened_after == Some(expected) && named_now == Some(expected)
}

/// Probe the actual configuration; no global root discovery or persistence.
pub fn open_preferences(root: &Path) -> Option<PreferenceRead> {
    PreferenceRead::open(config(root))
}

/// The setting's value, `None` for unreadable or ambiguous import evidence.
/// Steam's default is returned only for a genuinely absent setting in a
/// confirmed install-wide Steam section.
pub fn get(root: &Path, s: Setting) -> Option<bool> {
    open_preferences(root)?.read()?.get(s)
}

/// Change the setting. `Ok(false)` if it already had that value.
pub fn set(root: &Path, s: Setting, on: bool) -> Result<bool, String> {
    let path = config(root);
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!("{}: refusing to overwrite symlink or non-regular file", path.display()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let current = get_from_str(&text, s).ok_or_else(|| format!("{}: unreadable config.vdf", path.display()))?;
    if current == on {
        return Ok(false);
    }
    let (section, key) = s.place();
    let new = with_value(&text, section, key, if on { "1" } else { "0" })?;
    write_text_vdf_atomic(&path, &new).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(true)
}

struct TempCleanup {
    path: Option<std::path::PathBuf>,
}

impl Drop for TempCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn ensure_writable_regular_target(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "refusing to overwrite symlink or non-regular target",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Atomically persist a non-empty, syntactically valid text VDF document.
/// Rejects empty, NUL-containing, or truncated/unparseable payloads before
/// touching the filesystem so an existing VDF file can never be truncated.
pub(crate) fn write_text_vdf_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if text.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to write empty text VDF",
        ));
    }
    if text.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "refusing to write text VDF containing NUL byte",
        ));
    }
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let parsed = vdf::parse(body).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to write invalid or truncated VDF: {e}"),
        )
    })?;
    if parsed.0.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "refusing to write empty VDF root object",
        ));
    }
    write_vdf_atomic(path, text.as_bytes())
}

pub(crate) fn write_vdf_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    if bytes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to write empty VDF payload",
        ));
    }

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    let dir_meta = std::fs::symlink_metadata(dir)?;
    if !dir_meta.is_dir() || crate::is_symlink_or_reparse(&dir_meta) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "parent directory is not a real directory",
        ));
    }
    ensure_writable_regular_target(path)?;

    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.vdf");
    let pid = std::process::id();

    let (mut f, tmp) = 'open: {
        for _ in 0..32 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u32(pid);
            h.write_u64(seq);
            let tag = h.finish();
            let candidate = dir.join(format!(".{base_name}.{pid}-{seq}-{tag:016x}.steaminrust-tmp"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(file) => break 'open (file, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create unique temporary file"));
    };

    let mut cleanup = TempCleanup { path: Some(tmp.clone()) };
    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        let staged_len = f.metadata()?.len();
        if staged_len != bytes.len() as u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                format!("staged file size mismatch: expected {} bytes, got {staged_len}", bytes.len()),
            ));
        }
        Ok(())
    })();
    drop(f);
    write_res?;

    ensure_writable_regular_target(path)?;
    std::fs::rename(&tmp, path)?;
    cleanup.path = None;
    #[cfg(unix)]
    if let Ok(dir_file) = std::fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

#[cfg(test)]
fn value(text: &str, section: &[&str], key: &str) -> Option<String> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    vdf::parse(body).ok()?.path(section)?.str(key).map(String::from)
}

fn line_has_key(line: &str, indent: &str, key: &str) -> bool {
    let Some(rest) = line.strip_prefix(indent).and_then(|s| s.strip_prefix('"')) else { return false };
    let Some((found, after)) = rest.split_once('"') else { return false };
    found.eq_ignore_ascii_case(key) && after.chars().next().is_some_and(|c| c == '\t' || c == ' ')
}

fn find_section_span(lines: &[&str], section: &[&str]) -> Result<(usize, usize), String> {
    let mut start = 0;
    let mut end = lines.len();
    let mut found = None;
    for (depth, &seg) in section.iter().enumerate() {
        let indent = "\t".repeat(depth);
        let header = format!("{indent}\"{seg}\"");
        let open_brace = format!("{indent}{{");
        let close_brace = format!("{indent}}}");
        let opens: Vec<usize> = (start..end)
            .filter(|&i| lines[i].trim_end().eq_ignore_ascii_case(&header))
            .collect();
        let [open] = opens[..] else {
            return Err(format!("config.vdf: can't find the {seg} section"));
        };
        if lines.get(open + 1).map(|l| l.trim_end()) != Some(open_brace.as_str()) {
            return Err("config.vdf: unexpected layout".into());
        }
        let close = (open + 2..end)
            .find(|&i| lines[i].trim_end() == close_brace)
            .ok_or("config.vdf: unexpected layout")?;
        start = open + 2;
        end = close;
        found = Some((open, close));
    }
    found.ok_or_else(|| "config.vdf: unexpected layout".into())
}

fn vdf_preserved_except(before: &vdf::Obj, after: &vdf::Obj, section: &[&str], key: &str, expected_val: &str) -> bool {
    let Some((&head, tail)) = section.split_first() else {
        let before_other: Vec<_> = before
            .0
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case(key))
            .collect();
        let after_other: Vec<_> = after
            .0
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case(key))
            .collect();
        if before_other != after_other {
            return false;
        }
        let mut target_vals = after
            .0
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str());
        return target_vals.next() == Some(Some(expected_val)) && target_vals.next().is_none();
    };
    if before.0.len() != after.0.len() {
        return false;
    }
    let mut matched = 0usize;
    for ((bk, bv), (ak, av)) in before.0.iter().zip(after.0.iter()) {
        if bk != ak {
            return false;
        }
        if bk.eq_ignore_ascii_case(head) {
            matched += 1;
            let (Some(bo), Some(ao)) = (bv.as_obj(), av.as_obj()) else {
                return false;
            };
            if !vdf_preserved_except(bo, ao, tail, key, expected_val) {
                return false;
            }
        } else if bv != av {
            return false;
        }
    }
    matched == 1
}

/// The file with `section/key` set to `val`, or an error if it doesn't have
/// the shape we know how to edit safely.
fn with_value(text: &str, section: &[&str], key: &str, val: &str) -> Result<String, String> {
    if val.contains(['"', '\\', '\n', '\r', '\0']) {
        return Err("config.vdf: invalid setting value".into());
    }
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let parsed = vdf::parse(body).map_err(|e| format!("config.vdf: {e}"))?;
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let target = parsed.path(section).ok_or_else(|| format!("config.vdf: no {} section", section.last().unwrap()))?;
    let (open, close) = find_section_span(&lines, section)?;
    let indent = "\t".repeat(section.len());
    let quoted = format!("{indent}\"{key}\"");
    let keyed: Vec<usize> = (open + 2..close).filter(|&i| line_has_key(lines[i], &indent, key)).collect();
    let matches = target.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key)).count();
    if matches != keyed.len() || matches > 1 {
        return Err(format!("config.vdf: ambiguous {key} layout"));
    }
    let line = |nl: &str| format!("{quoted}\t\t\"{val}\"{nl}");
    if let Some(&i) = keyed.first() {
        // A single physical line can contain another key, including a game's
        // language or launch options. Only edit a standalone scalar line.
        if !lines[i].is_char_boundary(quoted.len()) {
            return Err("config.vdf: unexpected setting layout".into());
        }
        let after_key = lines[i][quoted.len()..].trim();
        let scalar = after_key.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        if scalar.is_none_or(|v| v.contains('"') || Some(v) != target.str(key)) {
            return Err("config.vdf: unexpected setting layout".into());
        }
        out[i] = line(eol(lines[i]));
    } else {
        out.insert(open + 2, line(eol(lines[open + 1])));
    }
    let new = format!("{bom}{}", out.concat());
    let reparsed = vdf::parse(new.strip_prefix('\u{feff}').unwrap_or(&new))
        .map_err(|e| format!("config.vdf: edit produced invalid VDF: {e}"))?;
    // Never write something Steam would read differently from what we meant,
    // and prove every unrelated section/key remained structurally identical.
    if reparsed.path(section).and_then(|sec| sec.str(key)) != Some(val) {
        return Err("config.vdf: edit didn't take".into());
    }
    if !vdf_preserved_except(&parsed, &reparsed, section, key, val) {
        return Err("config.vdf: edit would alter unrelated sections or keys".into());
    }
    Ok(new)
}

fn eol(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else if line.ends_with('\n') { "\n" } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AllowDownloadsDuringGameplay";
    const FILE: &str = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"ShaderCacheManager\"\n\t\t\t\t{\n\t\t\t\t\t\"App\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"7\"\n\t\t\t\t\t}\n\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"1\"\n\t\t\t\t}\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t\t\"CurrentCellID\"\t\t\"14\"\n\t\t\t}\n\t\t}\n\t}\n}\n";

    #[test]
    fn changes_one_line_in_place() {
        let new = with_value(FILE, STEAM, KEY, "0").unwrap();
        assert_eq!(new, FILE.replace("Gameplay\"\t\t\"1\"", "Gameplay\"\t\t\"0\""));
    }

    #[test]
    fn adds_a_missing_key_to_its_section() {
        let absent = FILE.replace("\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n", "");
        let new = with_value(&absent, STEAM, KEY, "0").unwrap();
        assert_eq!(value(&new, STEAM, KEY).as_deref(), Some("0"));
        assert_eq!(new.lines().count(), absent.lines().count() + 1);
        assert_eq!(value(&new, STEAM, "CurrentCellID").as_deref(), Some("14"));
        let shaders = with_value(FILE, SHADERS, "EnableShaderManagement", "0").unwrap();
        assert_eq!(value(&shaders, SHADERS, "EnableShaderManagement").as_deref(), Some("0"));
    }

    #[test]
    fn edits_the_direct_child_not_a_nested_one() {
        let new = with_value(FILE, SHADERS, "EnableShaderBackgroundProcessing", "0").unwrap();
        assert!(new.contains("\t\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"7\""));
        assert_eq!(value(&new, SHADERS, "EnableShaderBackgroundProcessing").as_deref(), Some("0"));
    }

    #[test]
    fn keeps_crlf() {
        let crlf = FILE.replace('\n', "\r\n");
        let new = with_value(&crlf, STEAM, KEY, "0").unwrap();
        assert_eq!(new, crlf.replace("Gameplay\"\t\t\"1\"", "Gameplay\"\t\t\"0\""));
    }

    #[test]
    fn refuses_odd_files() {
        let twice = FILE.replace("\t\t\t\t\"CurrentCellID\"", "\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t\t\"CurrentCellID\"");
        assert!(with_value(&twice, STEAM, KEY, "0").is_err());
        assert!(with_value("\"x\"\n{\n}\n", STEAM, KEY, "0").is_err());
    }

    #[test]
    fn preserves_settings_and_defaults_with_incomplete_metadata_or_unexpected_encoding() {
        // Missing ShaderCacheManager section keeps explicit Steam setting and shader defaults.
        let partial = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t}\n\t\t}\n\t}\n}\n";
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::ShaderPreCaching), Some(true));
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::ShaderBackgroundProcessing), Some(true));

        // An explicit invalid boolean is unknown, not an absent key;
        // the other valid fields and genuinely missing defaults still work.
        let weird_bools = FILE
            .replace("\"AllowDownloadsDuringGameplay\"\t\t\"1\"", "\"AllowDownloadsDuringGameplay\"\t\t\"\"")
            .replace("\"EnableShaderBackgroundProcessing\"\t\t\"1\"", "\"EnableShaderBackgroundProcessing\"\t\t\"false\"");
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::DownloadsDuringGameplay), None);
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::ShaderBackgroundProcessing), Some(false));
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::ShaderPreCaching), Some(true));

        // UTF-8 BOM, UTF-16 LE BOM, UTF-16 BE BOM, and non-UTF-8 bytes in unrelated keys still read cleanly.
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(FILE.as_bytes());
        assert_eq!(get_from_bytes(&utf8_bom, Setting::DownloadsDuringGameplay), Some(true));

        let mut utf16_le = vec![0xFF, 0xFE];
        for u in FILE.encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(get_from_bytes(&utf16_le, Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(&utf16_le, Setting::ShaderBackgroundProcessing), Some(true));

        let mut utf16_be = vec![0xFE, 0xFF];
        for u in FILE.encode_utf16() {
            utf16_be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(get_from_bytes(&utf16_be, Setting::DownloadsDuringGameplay), Some(true));

        let mut mixed_bytes = FILE.replace("\"CurrentCellID\"\t\t\"14\"", "\"PersonaName\"\t\t\"X\"").into_bytes();
        let pos = mixed_bytes.iter().position(|&b| b == b'X').unwrap();
        mixed_bytes.splice(pos..=pos, [0xB0, 0xA1]); // non-UTF-8 GBK bytes in unrelated key
        assert_eq!(get_from_bytes(&mixed_bytes, Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(&mixed_bytes, Setting::ShaderPreCaching), Some(true));

        // Corrupt/truncated VDF and odd-length UTF-16 BOM return None instead of fabricating defaults.
        assert_eq!(get_from_bytes(b"\"InstallConfigStore\" { broken", Setting::DownloadsDuringGameplay), None);
        assert_eq!(get_from_bytes(&[0xFF, 0xFE, 0x22], Setting::DownloadsDuringGameplay), None);

        // UTF-8 BOM and case-insensitive key editing preserve BOM and do not duplicate keys.
        let bom_str = format!("\u{feff}{}", FILE.replace("AllowDownloadsDuringGameplay", "allowdownloadsduringgameplay"));
        let edited = with_value(&bom_str, STEAM, KEY, "0").unwrap();
        assert!(edited.starts_with('\u{feff}'));
        assert_eq!(get_from_str(&edited, Setting::DownloadsDuringGameplay), Some(false));
        assert_eq!(edited.matches("DownloadsDuringGameplay").count(), 1);
    }

    // Synthetic source text only: never read an installed Steam root.
    fn preference_doc(steam: &str) -> String {
        [r#""InstallConfigStore" { "Software" { "Valve" { "Steam" { "#,
            steam, " } } } }"].concat()
    }

    #[test]
    fn w52_steam_pref_opened_and_named_generation_must_both_match() {
        // Synthetic identities only; replacement, mutation, revoked or
        // unavailable stamps cannot publish a known-generation snapshot.
        assert!(same_preference_generation(&1, Some(&1), Some(&1)));
        assert!(!same_preference_generation(&1, Some(&2), Some(&1)));
        assert!(!same_preference_generation(&1, Some(&1), Some(&2)));
        assert!(!same_preference_generation(&1, None, Some(&1)));
        assert!(!same_preference_generation(&1, Some(&1), None));
    }

    #[test]
    fn w52_steam_pref_batch_decodes_and_parses_once_with_same_field_rules() {
        use std::cell::Cell;
        let decodes = Cell::new(0);
        let parses = Cell::new(0);
        let bytes = preference_doc(r#""AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" "EnableShaderBackgroundProcessing" "1" }"#);
        let values = preferences_from_bytes_with(bytes.as_bytes(), |bytes| {
            decodes.set(decodes.get() + 1);
            decode_vdf_lossy(bytes)
        }, |text| {
            parses.set(parses.get() + 1);
            vdf::parse(text).ok().map(|doc| project_preferences(&doc))
        });
        assert_eq!(decodes.get(), 1);
        assert_eq!(parses.get(), 1);
        assert_eq!(values.get(Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(values.get(Setting::ShaderPreCaching), Some(false));
        assert_eq!(values.get(Setting::ShaderBackgroundProcessing), Some(true));
        assert_eq!(preferences_from_bytes(preference_doc("").as_bytes()), Preferences {
            downloads_during_gameplay: Some(false),
            shader_pre_caching: Some(true),
            shader_background_processing: Some(true),
        });
        let mixed = preference_doc(r#""AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" "enableshadermanagement" "1"
                "EnableShaderBackgroundProcessing" "off" }"#);
        assert_eq!(preferences_from_bytes(mixed.as_bytes()), Preferences {
            downloads_during_gameplay: Some(true),
            shader_pre_caching: None,
            shader_background_processing: Some(false),
        });
        assert_eq!(preferences_from_bytes(b"\"Other\" {}"), Preferences::default());
        assert_eq!(preferences_from_bytes(b"\"InstallConfigStore\" { bad"), Preferences::default());
    }

    #[test]
    fn w52_steam_pref_read_unique_boolean_or_absent_not_first_alias_or_default() {
        for setting in [
            Setting::DownloadsDuringGameplay,
            Setting::ShaderPreCaching,
            Setting::ShaderBackgroundProcessing,
        ] {
            let (section, key) = setting.place();
            let doc = |fields: &str| {
                if section == SHADERS {
                    preference_doc(&["\"ShaderCacheManager\" { ", fields, " }"].concat())
                } else {
                    preference_doc(fields)
                }
            };
            let field = |value: &str| format!("\"{key}\" \"{value}\"");
            let alias = key.to_ascii_lowercase();
            assert_eq!(get_from_bytes(doc("").as_bytes(), setting), Some(setting.default()));
            for (value, expected) in [("1", true), ("0", false), ("TrUe", true),
                ("off", false), ("YES", true), ("no", false), (" on ", true)]
            {
                let text = doc(&format!("\"{alias}\" \"{value}\""));
                assert_eq!(get_from_bytes(text.as_bytes(), setting), Some(expected));
            }
            for invalid in ["", "2", "-1", "01", "unknown", "1.0", "\u{FFFD}"] {
                let text = doc(&field(invalid));
                assert_eq!(get_from_bytes(text.as_bytes(), setting), None, "{key}: {invalid:?}");
            }
            for (first, second) in [("1", "0"), ("0", "1"), ("1", "1"), ("invalid", "1")] {
                let text = doc(&format!("{} \"{alias}\" \"{second}\"", field(first)));
                assert_eq!(get_from_bytes(text.as_bytes(), setting), None, "duplicate {key}");
            }
            let object = doc(&format!("\"{key}\" {{ \"old\" \"1\" }}"));
            assert_eq!(get_from_bytes(object.as_bytes(), setting), None);
        }
    }

    #[test]
    fn w52_steam_pref_read_confirmed_install_scope_no_other_account_or_vendor() {
        // Install-wide flags do not belong to a userdata account. This
        // synthetic old account object and sibling vendor never fill a
        // missing field, nor may a repeated case alias choose the first.
        let settings = [
            Setting::DownloadsDuringGameplay,
            Setting::ShaderPreCaching,
            Setting::ShaderBackgroundProcessing,
        ];
        let other = r#""UserLocalConfigStore" { "Software" { "Valve" { "Steam" {
            "AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" "EnableShaderBackgroundProcessing" "0" }
        } } } }"#;
        let global = preference_doc("");
        let both = [other, &global].concat();
        let wrong_vendor = r#""InstallConfigStore" { "Software" { "OtherVendor" { "Steam" {
            "AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" "EnableShaderBackgroundProcessing" "0" }
        } } } }"#;
        for setting in settings {
            assert_eq!(get_from_bytes(wrong_vendor.as_bytes(), setting), None);
            assert_eq!(get_from_bytes(other.as_bytes(), setting), None);
            assert_eq!(get_from_bytes(both.as_bytes(), setting), Some(setting.default()));
            assert_eq!(get_from_bytes(b"\"other\" {}", setting), None);
            assert_eq!(get_from_bytes(b"// no install object", setting), None);
        }
        let duplicate_root = [global.as_str(), &global.to_ascii_lowercase()].concat();
        let duplicate_steam = r#""InstallConfigStore" { "Software" { "Valve" {
            "Steam" { "AllowDownloadsDuringGameplay" "1" }
            "steam" { "AllowDownloadsDuringGameplay" "0" }
        } } }"#;
        for text in [duplicate_root.as_str(), duplicate_steam] {
            for setting in settings {
                assert_eq!(get_from_bytes(text.as_bytes(), setting), None);
            }
        }
        let mixed = preference_doc(r#""AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" }
            "shadercachemanager" { "EnableShaderManagement" "1" }"#);
        assert_eq!(get_from_bytes(mixed.as_bytes(), Setting::DownloadsDuringGameplay), Some(true));
        for setting in [Setting::ShaderPreCaching, Setting::ShaderBackgroundProcessing] {
            assert_eq!(get_from_bytes(mixed.as_bytes(), setting), None);
        }
        let wrong_type = preference_doc(r#""ShaderCacheManager" "broken""#);
        assert_eq!(get_from_bytes(wrong_type.as_bytes(), Setting::ShaderPreCaching), None);
    }

    #[test]
    fn w52_steam_pref_read_damaged_scoped_keys_and_unrelated_lossy_values() {
        let mut broken = preference_doc(r#""AllowDownloadsDuringGameplaX" "1""#).into_bytes();
        let index = broken.iter().position(|&b| b == b'X').unwrap();
        broken[index] = 0xFF;
        // A lost key byte must not look like an absent false default.
        assert_eq!(get_from_bytes(&broken, Setting::DownloadsDuringGameplay), None);
        let mut valid = preference_doc(r#""AllowDownloadsDuringGameplay" "1"
            "ShaderCacheManager" { "EnableShaderManagement" "0" }
            "unrelated" "X""#).into_bytes();
        let index = valid.iter().position(|&b| b == b'X').unwrap();
        valid[index] = 0xFF;
        assert_eq!(get_from_bytes(&valid, Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(&valid, Setting::ShaderPreCaching), Some(false));
        assert_eq!(get_from_bytes(&valid, Setting::ShaderBackgroundProcessing), Some(true));
        let damaged_value = preference_doc(r#""AllowDownloadsDuringGameplay" "X""#);
        let mut bytes = damaged_value.into_bytes();
        let index = bytes.iter().position(|&b| b == b'X').unwrap();
        bytes[index] = 0xFF;
        assert_eq!(get_from_bytes(&bytes, Setting::DownloadsDuringGameplay), None);
        bytes.truncate(bytes.len() - 5);
        assert_eq!(get_from_bytes(&bytes, Setting::DownloadsDuringGameplay), None);
    }

    #[test]
    fn scoped_edit_preserves_game_options_percent_language_and_sibling_sections() {
        let with_apps_and_sibling = concat!(
            "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n",
            "\t\t\"OtherVendor\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t}\n\t\t}\n",
            "\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n",
            "\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t\t\"440\"\n\t\t\t\t\t{\n",
            "\t\t\t\t\t\t\"LaunchOptions\"\t\t\"MANGOHUD=1 %command% --fmt=100% --lang=\\\"zh-CN\\\"\"\n",
            "\t\t\t\t\t\t\"language\"\t\t\"schinese\"\n",
            "\t\t\t\t\t}\n\t\t\t\t}\n",
            "\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n",
            "\t\t\t}\n\t\t}\n\t}\n}\n"
        );
        let edited = with_value(with_apps_and_sibling, STEAM, KEY, "0").unwrap();
        assert_eq!(get_from_str(&edited, Setting::DownloadsDuringGameplay), Some(false));
        assert!(edited.contains("\"LaunchOptions\"\t\t\"MANGOHUD=1 %command% --fmt=100% --lang=\\\"zh-CN\\\"\""));
        assert!(edited.contains("\"language\"\t\t\"schinese\""));
        // Unrelated sibling OtherVendor/Steam setting stays untouched.
        assert_eq!(value(&edited, &["InstallConfigStore", "Software", "OtherVendor", "Steam"], KEY).as_deref(), Some("1"));
    }

    #[test]
    fn refuses_to_erase_a_language_on_the_same_line_or_create_missing_sections() {
        let same_line = FILE.replace(
            "\"AllowDownloadsDuringGameplay\"\t\t\"1\"",
            "\"AllowDownloadsDuringGameplay\"\t\t\"1\" \"language\" \"schinese\"",
        );
        assert!(with_value(&same_line, STEAM, KEY, "0").is_err());
        let mixed = FILE.replace("\"AllowDownloadsDuringGameplay\"", "  \"AllowDownloadsDuringGameplay\"");
        assert!(with_value(&mixed, STEAM, KEY, "0").is_err());
        let missing = FILE.replace("ShaderCacheManager", "Other");
        assert!(with_value(&missing, SHADERS, "EnableShaderManagement", "0").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn set_uses_excl_temp_and_never_follows_planted_tmp_symlink() {
        let dir = std::env::temp_dir().join(format!("sir-steam-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_dir = dir.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let vdf_path = cfg_dir.join("config.vdf");
        std::fs::write(&vdf_path, FILE).unwrap();

        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep-me").unwrap();
        // Plant the old predictable `.vdf.steaminrust-tmp` symlink!
        let planted = vdf_path.with_extension("vdf.steaminrust-tmp");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        assert_eq!(set(&dir, Setting::DownloadsDuringGameplay, false), Ok(true));
        assert_eq!(get(&dir, Setting::DownloadsDuringGameplay), Some(false));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me", "planted temp symlink was followed!");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_text_vdf_atomic_anti_truncation_guards_leave_original_intact_and_zero_temp_files() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("sir-vdf-atomic-{}-{nonce}", std::process::id()));
        let cfg_dir = dir.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let vdf_path = cfg_dir.join("config.vdf");
        std::fs::write(&vdf_path, FILE).unwrap();

        // Empty bytes, empty/whitespace text, NUL-corrupted text, truncated VDF,
        // and empty root VDF must ALL fail before replacing or truncating config.vdf.
        assert_eq!(write_vdf_atomic(&vdf_path, b"").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(write_text_vdf_atomic(&vdf_path, "").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(write_text_vdf_atomic(&vdf_path, "   \r\n\t ").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(
            write_text_vdf_atomic(&vdf_path, "\"InstallConfigStore\"\n{\n\t\"k\"\t\"a\0b\"\n}\n").unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            write_text_vdf_atomic(&vdf_path, "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{").unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            write_text_vdf_atomic(&vdf_path, "// comment only\n").unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );

        // Original VDF stays byte-for-byte untouched and no temp files remain.
        assert_eq!(std::fs::read_to_string(&vdf_path).unwrap(), FILE);
        let entries: Vec<_> = std::fs::read_dir(&cfg_dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.vdf")]);

        // Directory target is rejected cleanly with zero leaked temp files.
        let dir_target = cfg_dir.join("as-dir.vdf");
        std::fs::create_dir(&dir_target).unwrap();
        assert_eq!(
            write_text_vdf_atomic(&dir_target, FILE).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(dir_target.is_dir());
        std::fs::remove_dir(&dir_target).unwrap();

        // Valid edit replaces atomically and leaves zero temp debris.
        assert_eq!(set(&dir, Setting::DownloadsDuringGameplay, false), Ok(true));
        assert_eq!(get(&dir, Setting::DownloadsDuringGameplay), Some(false));
        let entries_after: Vec<_> = std::fs::read_dir(&cfg_dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries_after, vec![std::ffi::OsString::from("config.vdf")]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_vdf_lossy_rejects_empty_boms_and_nul_corruption() {
        assert!(decode_vdf_lossy(b"").is_none());
        assert!(decode_vdf_lossy(&[0xEF, 0xBB, 0xBF]).is_none());
        assert!(decode_vdf_lossy(&[0xFF, 0xFE]).is_none());
        assert!(decode_vdf_lossy(&[0xFE, 0xFF]).is_none());
        assert!(decode_vdf_lossy(b"\"a\" { \"b\" \"c\0d\" }").is_none());
        assert!(decode_vdf_lossy(&[0xFF, 0xFE, 0x22, 0x00, 0x00, 0x00]).is_none());
        assert!(decode_vdf_lossy(&[0xFE, 0xFF, 0x00, 0x22, 0x00, 0x00]).is_none());
    }

    #[test]
    fn config_vdf_edit_preserves_compat_tool_mapping_and_wine_emulation_store_command_options() {
        let rich = concat!(
            "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n",
            "\t\t\t\t\"CompatToolMapping\"\n\t\t\t\t{\n",
            "\t\t\t\t\t\"0\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"name\"\t\t\"proton_experimental_arm64\"\n\t\t\t\t\t\t\"priority\"\t\t\"75\"\n\t\t\t\t\t}\n",
            "\t\t\t\t\t\"553420\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"name\"\t\t\"WC-Proton-9\"\n\t\t\t\t\t\t\"priority\"\t\t\"250\"\n\t\t\t\t\t}\n",
            "\t\t\t\t}\n",
            "\t\t\t\t\"apps\"\n\t\t\t\t{\n",
            "\t\t\t\t\t\"553420\"\n\t\t\t\t\t{\n",
            "\t\t\t\t\t\t\"LaunchOptions\"\t\t\"WINEPREFIX=\\\"/home/deck/Wine Cellar/TUNIC (2022)\\\" WINEDLLOVERRIDES=\\\"dinput8=n,b;dbghelp=n,b\\\" /usr/libexec/armada/armada-game-launch %command% --lang=\\\"zh-CN\\\"\"\n",
            "\t\t\t\t\t}\n",
            "\t\t\t\t}\n",
            "\t\t\t\t\"ShaderCacheManager\"\n\t\t\t\t{\n\t\t\t\t\t\"EnableShaderManagement\"\t\t\"1\"\n\t\t\t\t}\n",
            "\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n",
            "\t\t\t}\n\t\t}\n\t}\n}\n",
        );
        let edited = with_value(rich, STEAM, KEY, "0").unwrap();
        assert_eq!(value(&edited, STEAM, KEY).as_deref(), Some("0"));
        assert_eq!(
            value(&edited, &["InstallConfigStore", "Software", "Valve", "Steam", "CompatToolMapping", "553420"], "name").as_deref(),
            Some("WC-Proton-9")
        );
        assert_eq!(
            value(&edited, &["InstallConfigStore", "Software", "Valve", "Steam", "apps", "553420"], "LaunchOptions").as_deref(),
            Some(r#"WINEPREFIX="/home/deck/Wine Cellar/TUNIC (2022)" WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" /usr/libexec/armada/armada-game-launch %command% --lang="zh-CN""#)
        );
        // Invalid setting values attempting VDF syntax injection are rejected.
        assert!(with_value(rich, STEAM, KEY, "0\" \"injected\" \"1").is_err());
        assert!(with_value(rich, STEAM, KEY, "0\n").is_err());
    }
}
