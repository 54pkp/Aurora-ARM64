//! Non-Steam games share the desktop library's local entries. Steam's list is
//! read only when the user asks to see it and no entries are preselected.

use super::paint::{self, Kind};
use super::screens::library_search::Query;
use super::screens::{apply_page_target, button, compact_row, empty, heading, library_search_box, page_target, with_library};
use super::steam_skin::SpPalette;
use super::steam_ui::modals::zoo;
use super::{BigPicture, Frame, Page, Tab};
use crate::builtin::library::{ResolvedShortcutLaunch, ShortcutPropertyDraft, ShortcutPropertyField,
    ShortcutPropertySaveError, ShortcutPropertyValues};
use egui::{Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use local::shortcuts::Shortcut;
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};
use ui::icons;

/// Raster image extensions browsable by the gamepad-native Custom Cover picker.
const COVER_BROWSER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];
/// Maximum accepted cover image size (8 MiB).
const MAX_COVER_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// System and hardware-sensitive prefixes unconditionally denied by the cover browser.
const DENIED_COVER_PREFIXES: &[&str] = &["/run/vela-npu/power", "/proc", "/sys", "/dev", "/etc"];

fn is_denied_cover_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return true;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("shortcuts.vdf"))
    {
        return true;
    }
    let normalized = raw.replace('\\', "/");
    DENIED_COVER_PREFIXES.iter().any(|prefix| {
        normalized == *prefix
            || normalized
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_steam_grid_or_vdf_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    normalized.ends_with("/shortcuts.vdf")
        || normalized.contains("/userdata/") && normalized.contains("/config/grid")
}

fn has_allowed_cover_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| COVER_BROWSER_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(ext)))
}

fn valid_cover_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

#[derive(Clone, Debug)]
struct CoverRoot {
    label: String,
    path: PathBuf,
}

#[derive(Clone)]
struct CoverEntry {
    name: String,
    path: PathBuf,
    is_dir: bool,
    preview_url: Option<String>,
    source_version: Option<CoverSourceVersion>,
    preview_started: bool,
    gesture: Option<PickerGesture<CoverChoice>>,
}

// Bind the listed preview to the file that is actually opened for import.
// On Odin/Linux inode + change time also catch same-size replacements with
// a restored mtime. Comparing the opened handle keeps path validation from
// blessing a different file between lookup and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CoverSourceVersion {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    object: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl CoverSourceVersion {
    fn of(meta: &std::fs::Metadata) -> Option<Self> {
        if !meta.is_file() || local::is_symlink_or_reparse(meta)
            || meta.len() == 0 || meta.len() > MAX_COVER_IMAGE_BYTES
        {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            object: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        })
    }
}

fn discover_cover_roots() -> Vec<CoverRoot> {
    let mut roots = Vec::new();
    let home = {
        #[cfg(windows)]
        {
            std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(PathBuf::from)
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        }
    };
    if let Some(home_dir) = home
        && let Ok(canon) = std::fs::canonicalize(&home_dir)
        && !is_denied_cover_path(&canon)
        && canon.is_dir()
    {
        roots.push(CoverRoot { label: t!("Home").to_string(), path: canon });
    }

    #[cfg(target_os = "linux")]
    {
        let mut media_bases = Vec::new();
        if let Some(user) = std::env::var_os("USER")
            .or_else(|| std::env::var_os("LOGNAME"))
            .and_then(|u| u.into_string().ok())
            .filter(|u| !u.is_empty() && !u.contains('/') && !u.contains('\0') && u != "." && u != "..")
        {
            media_bases.push(PathBuf::from("/run/media").join(user));
        }
        media_bases.push(PathBuf::from("/mnt"));

        for base in media_bases {
            let Ok(rd) = std::fs::read_dir(&base) else { continue };
            let mut subdirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            subdirs.sort();
            for sub in subdirs {
                let Ok(meta) = std::fs::symlink_metadata(&sub) else { continue };
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    continue;
                }
                let Ok(canon) = std::fs::canonicalize(&sub) else { continue };
                if is_denied_cover_path(&canon) || roots.iter().any(|r| r.path == canon) {
                    continue;
                }
                if std::fs::read_dir(&canon).is_err() {
                    continue;
                }
                let label = sub
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| canon.display().to_string());
                roots.push(CoverRoot { label, path: canon });
            }
        }
    }

    roots
}

fn aurora_custom_covers_dir() -> Option<PathBuf> {
    crate::local_art::shortcut_cover_store()
}

// Never offer the Aurora cover store as a source to another account's
// picker. Existing associations remain readable through the normal library.
fn in_private_cover_store(path: &Path) -> bool {
    in_private_cover_store_at(path, aurora_custom_covers_dir().as_deref())
}

fn in_private_cover_store_at(path: &Path, root: Option<&Path>) -> bool {
    root.is_some_and(|root| path.starts_with(root)
        || std::fs::canonicalize(root).is_ok_and(|canonical| path.starts_with(canonical)))
}

fn owner_cover_store(root: &Path, owner: u64) -> Option<PathBuf> {
    (owner != 0).then(|| root.join(local::shortcuts::plugin_shortcut_owner_tag(owner)))
}

fn path_within_roots(canonical: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots.iter().any(|root| canonical.starts_with(root))
}

fn ancestors_have_symlink(path: &Path, root: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return true;
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if !meta.file_type().is_symlink() => {}
            _ => return true,
        }
    }
    false
}

fn validate_cover_browser_dir(dir: &Path, allowed_roots: &[PathBuf]) -> Result<PathBuf, &'static str> {
    if is_denied_cover_path(dir) || !dir.is_absolute() {
        return Err("Invalid cover image path.");
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|_| "Invalid cover image path.")?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("Invalid cover image path.");
    }
    let canon = std::fs::canonicalize(dir).map_err(|_| "Invalid cover image path.")?;
    if is_denied_cover_path(&canon) || in_private_cover_store(&canon) || !path_within_roots(&canon, allowed_roots) {
        return Err("Invalid cover image path.");
    }
    Ok(canon)
}

fn open_cover_image_nofollow(path: &Path) -> Result<std::fs::File, &'static str> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| "Invalid cover image path.")
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::fs::File::open(path).map_err(|_| "Cover image file not found.")
    }
}

#[cfg(test)]
fn read_and_validate_cover_image(path: &Path, allowed_roots: &[PathBuf]) -> Result<(Vec<u8>, &'static str), &'static str> {
    read_cover_source(path, allowed_roots, None)
}

fn read_cover_source(
    path: &Path,
    allowed_roots: &[PathBuf],
    expected: Option<CoverSourceVersion>,
) -> Result<(Vec<u8>, &'static str), &'static str> {
    read_cover_source_in(path, allowed_roots, expected, aurora_custom_covers_dir().as_deref())
}

fn read_cover_source_in(
    path: &Path,
    allowed_roots: &[PathBuf],
    expected: Option<CoverSourceVersion>,
    private_store: Option<&Path>,
) -> Result<(Vec<u8>, &'static str), &'static str> {
    if is_denied_cover_path(path) {
        return Err("Invalid cover image path.");
    }
    if !path.is_absolute() {
        return Err("Cover image path must be an absolute file path.");
    }
    if !has_allowed_cover_extension(path) {
        return Err("Unsupported cover image format. Choose a PNG, JPG, WebP, BMP, or GIF file.");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "Cover image file not found.")?;
    if meta.file_type().is_symlink() {
        return Err("Invalid cover image path.");
    }
    if !meta.file_type().is_file() {
        return Err("Cover image path must point to an image file.");
    }
    let canon = std::fs::canonicalize(path).map_err(|_| "Invalid cover image path.")?;
    if is_denied_cover_path(&canon) || in_private_cover_store_at(&canon, private_store) {
        return Err("Invalid cover image path.");
    }
    let Some(matching_root) = allowed_roots.iter().find(|r| canon.starts_with(r)) else {
        return Err("Invalid cover image path.");
    };
    if path.starts_with(matching_root) && ancestors_have_symlink(path, matching_root) {
        return Err("Invalid cover image path.");
    }
    let mut file = open_cover_image_nofollow(&canon)?;
    let fmeta = file.metadata().map_err(|_| "Cover image file not found.")?;
    let version = CoverSourceVersion::of(&fmeta).ok_or("Invalid cover image path.")?;
    if expected.is_some_and(|preview| preview != version) {
        return Err("Invalid cover image path.");
    }
    let mut bytes = Vec::with_capacity((version.len as usize).min(64 * 1024));
    (&mut file).take(MAX_COVER_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cover image file not found.")?;
    let after = file.metadata().ok().as_ref().and_then(CoverSourceVersion::of);
    let at_path = std::fs::symlink_metadata(path).ok().as_ref().and_then(CoverSourceVersion::of);
    if bytes.len() as u64 != version.len || after != Some(version) || at_path != Some(version) {
        return Err("Invalid cover image path.");
    }
    let ext = valid_cover_magic(&bytes)
        .ok_or("Unsupported cover image format. Choose a PNG, JPG, WebP, BMP, or GIF file.")?;
    Ok((bytes, ext))
}

/// Validate and copy a selected cover image into Aurora's own XDG data
/// directory. Never mutates Steam's `shortcuts.vdf` or Steam `grid/` dirs.
#[cfg(test)]
fn import_cover_to_aurora_store(
    source: &Path,
    allowed_roots: &[PathBuf],
    store_dir: &Path,
) -> Result<PathBuf, &'static str> {
    publish_cover_to_aurora_store(source, allowed_roots, store_dir, None)
}

fn publish_cover_to_aurora_store(
    source: &Path,
    allowed_roots: &[PathBuf],
    store_dir: &Path,
    expected: Option<CoverSourceVersion>,
) -> Result<PathBuf, &'static str> {
    publish_cover_to_aurora_store_in(source, allowed_roots, store_dir, expected,
        aurora_custom_covers_dir().as_deref())
}

fn publish_cover_to_aurora_store_in(
    source: &Path,
    allowed_roots: &[PathBuf],
    store_dir: &Path,
    expected: Option<CoverSourceVersion>,
    private_store: Option<&Path>,
) -> Result<PathBuf, &'static str> {
    if is_denied_cover_path(store_dir) || is_steam_grid_or_vdf_path(store_dir) {
        return Err("Invalid cover image path.");
    }
    let (bytes, ext) = read_cover_source_in(source, allowed_roots, expected, private_store)?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    // Never write through a redirected account directory or a pre-existing
    // deterministic staging name. Atomic publication leaves existing readers
    // with either the old complete image or the new complete image.
    if !store_dir.is_absolute() || store_dir.ancestors().any(|p| match std::fs::symlink_metadata(p) {
        Ok(m) => !m.is_dir() || local::is_symlink_or_reparse(&m),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }) {
        return Err("Invalid cover image path.");
    }
    std::fs::create_dir_all(store_dir).map_err(|_| "Invalid cover image path.")?;
    let dest = store_dir.join(format!("{hex}.{ext}"));
    let mut tmp = tempfile::NamedTempFile::new_in(store_dir).map_err(|_| "Invalid cover image path.")?;
    std::io::Write::write_all(&mut tmp, &bytes).map_err(|_| "Invalid cover image path.")?;
    tmp.persist(&dest).map_err(|_| "Invalid cover image path.")?;
    Ok(dest)
}

fn list_cover_dir(dir: &Path, allowed_roots: &[PathBuf]) -> Result<Vec<CoverEntry>, &'static str> {
    let canon = validate_cover_browser_dir(dir, allowed_roots)?;
    let rd = std::fs::read_dir(&canon).map_err(|_| "Invalid cover image path.")?;
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let path = item.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') || is_denied_cover_path(&path) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            if let Ok(sub_canon) = std::fs::canonicalize(&path)
                && !is_denied_cover_path(&sub_canon)
                && !in_private_cover_store(&sub_canon)
                && path_within_roots(&sub_canon, allowed_roots)
            {
                entries.push(CoverEntry { name, path: sub_canon, is_dir: true,
                    preview_url: None, source_version: None, preview_started: false, gesture: None });
            }
        } else if meta.file_type().is_file()
            && has_allowed_cover_extension(&path)
            && meta.len() > 0
            && meta.len() <= MAX_COVER_IMAGE_BYTES
        {
            let preview_url = local::shortcuts::resolve_cover_url(path.to_str());
            let source_version = CoverSourceVersion::of(&meta);
            entries.push(CoverEntry { name, path, is_dir: false,
                preview_url, source_version, preview_started: false, gesture: None });
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

struct CoverBrowser {
    target_key: Id,
    target_name: String,
    expected: Option<crate::builtin::library::ShortcutPropertyDraft>,
    manage_parent: Option<ShortcutCoverParent>,
    roots: Vec<CoverRoot>,
    active_root: usize,
    current_dir: PathBuf,
    entries: Vec<CoverEntry>,
    revision: u64,
}

impl CoverBrowser {
    fn new(target_key: Id, target_name: String) -> Self {
        let roots = discover_cover_roots();
        let current_dir = roots.first().map(|r| r.path.clone()).unwrap_or_default();
        let mut browser = Self {
            target_key,
            target_name,
            expected: None,
            manage_parent: None,
            roots,
            active_root: 0,
            current_dir,
            entries: Vec::new(),
            revision: 0,
        };
        browser.reload();
        browser
    }

    fn root_paths(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| r.path.clone()).collect()
    }

    fn reload(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        let allowed = self.root_paths();
        if self.current_dir.as_os_str().is_empty() {
            self.entries.clear();
            return;
        }
        self.entries = list_cover_dir(&self.current_dir, &allowed).unwrap_or_default();
    }

    fn can_go_up(&self) -> bool {
        self.roots
            .get(self.active_root)
            .is_some_and(|root| self.current_dir != root.path && self.current_dir.starts_with(&root.path))
    }

    fn go_up(&mut self) {
        if !self.can_go_up() {
            return;
        }
        if let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) {
            let allowed = self.root_paths();
            if validate_cover_browser_dir(&parent, &allowed).is_ok() {
                self.current_dir = parent;
                self.reload();
            }
        }
    }

    fn select_root(&mut self, index: usize) {
        if let Some(root) = self.roots.get(index) {
            self.active_root = index;
            self.current_dir = root.path.clone();
            self.reload();
        }
    }

    fn enter_dir(&mut self, dir: PathBuf) {
        let allowed = self.root_paths();
        if let Ok(canon) = validate_cover_browser_dir(&dir, &allowed) {
            self.current_dir = canon;
            self.reload();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopProgram {
    name: String,
    exe: PathBuf,
    args: Vec<String>,
}

// Desktop Entry Exec is an argv vector, not a shell command. Discard file/URL
// placeholders (no document was chosen), while keeping arguments such as
// "flatpak run org.example.Game" and literal percent signs intact.
fn desktop_argv(raw: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let (mut token, mut quote, mut escaped, mut present) = (String::new(), false, false, false);
    for ch in raw.chars() {
        if escaped { token.push(ch); escaped = false; present = true; }
        else if ch == '\\' { escaped = true; }
        else if ch == '"' { quote = !quote; present = true; }
        else if !quote && ch.is_whitespace() {
            if present { words.push(std::mem::take(&mut token)); present = false; }
        } else if ch.is_control() { return None; }
        else { token.push(ch); present = true; }
    }
    if escaped || quote { return None; }
    if present { words.push(token); }
    let mut argv = Vec::new();
    for (index, word) in words.into_iter().enumerate() {
        let mut expanded = String::new();
        let mut chars = word.chars();
        let mut field = false;
        while let Some(ch) = chars.next() {
            if ch != '%' { expanded.push(ch); continue; }
            match chars.next()? {
                '%' => expanded.push('%'),
                'u'|'U'|'f'|'F'|'d'|'D'|'n'|'N'|'v'|'m'|'i'|'c'|'k' if index != 0 => field = true,
                _ => return None,
            }
        }
        if index == 0 && expanded.is_empty() || expanded.eq_ignore_ascii_case("%command%") { return None; }
        if !field || !expanded.is_empty() { argv.push(expanded); }
    }
    (!argv.is_empty()).then_some(argv)
}

fn parse_desktop_program(raw: &str) -> Option<DesktopProgram> {
    let (mut group, mut name, mut exec) = (false, "", "");
    for line in raw.lines().map(str::trim) {
        if line.starts_with('[') { group = line == "[Desktop Entry]"; continue; }
        if !group || line.starts_with('#') { continue; }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key {
            "Type" if value != "Application" => return None,
            "NoDisplay" | "Hidden" if value.eq_ignore_ascii_case("true") => return None,
            "Name" => name = value,
            "Exec" => exec = value,
            _ => {}
        }
    }
    if name.is_empty() || name.chars().any(char::is_control) { return None; }
    let mut argv = desktop_argv(exec)?.into_iter();
    let exe = PathBuf::from(argv.next()?);
    // Desktop catalogs describe POSIX executables even when examined by
    // the offline Windows test host. Host-specific validation occurs on pick.
    let absolute = exe.is_absolute() || exe.to_str()?.starts_with('/');
    if is_denied_cover_path(&exe) || !absolute && (exe.components().count() != 1 || exe.to_str()?.starts_with('.')) { return None; }
    Some(DesktopProgram { name: name.to_owned(), exe, args: argv.collect() })
}

// Keep literal arguments round-trippable through the library's existing
// shell_words tokenizer. No shell, interpolation or execution occurs here.
fn program_args(args: &[String]) -> String {
    args.iter().map(|s| format!("\"{}\"", s.replace('"', "\"'\"'\""))).collect::<Vec<_>>().join(" ")
}

fn program_home() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key).filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Bounded catalog scan budgets so large or slow directories cannot stall the
/// UI thread or exhaust memory.
const PROGRAM_SCAN_MAX_ENTRIES: usize = 2048;
const PROGRAM_SCAN_MAX_ROWS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProgramScanLimits {
    max_entries: usize,
    max_rows: usize,
}

impl Default for ProgramScanLimits {
    fn default() -> Self {
        Self {
            max_entries: PROGRAM_SCAN_MAX_ENTRIES,
            max_rows: PROGRAM_SCAN_MAX_ROWS,
        }
    }
}

static NEXT_PROGRAM_BROWSER_INSTANCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn next_program_browser_instance() -> u64 {
    NEXT_PROGRAM_BROWSER_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn default_installed_catalogs() -> Option<Vec<PathBuf>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    // User entries shadow same-id system entries, including Hidden=true tombstones.
    let mut catalogs: Vec<_> = program_home()
        .map(|p| p.join(".local/share/applications"))
        .into_iter()
        .collect();
    catalogs.extend(
        ["/usr/share/applications", "/var/lib/flatpak/exports/share/applications"]
            .map(PathBuf::from),
    );
    Some(catalogs)
}

enum ProgramPathCheck {
    Valid(PathBuf),
    Excluded,
    IoError,
}

fn program_file_path_classified(path: &Path, root: &Path) -> ProgramPathCheck {
    if !path.is_absolute()
        || !path.starts_with(root)
        || is_denied_cover_path(path)
        || in_private_cover_store(path)
    {
        return ProgramPathCheck::Excluded;
    }
    for ancestor in path.ancestors().take_while(|a| a.starts_with(root)) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if local::is_symlink_or_reparse(&meta) => return ProgramPathCheck::Excluded,
            Ok(_) => {}
            Err(_) => return ProgramPathCheck::IoError,
        }
    }
    let canon = match std::fs::canonicalize(path) {
        Ok(canon) => canon,
        Err(_) => return ProgramPathCheck::IoError,
    };
    if !canon.starts_with(root) || is_denied_cover_path(&canon) || in_private_cover_store(&canon) {
        return ProgramPathCheck::Excluded;
    }
    ProgramPathCheck::Valid(canon)
}

fn program_file_path(path: &Path, root: &Path) -> Option<PathBuf> {
    match program_file_path_classified(path, root) {
        ProgramPathCheck::Valid(canon) => Some(canon),
        ProgramPathCheck::Excluded | ProgramPathCheck::IoError => None,
    }
}

fn program_file_type(path: &Path, meta: &std::fs::Metadata) -> bool {
    if !meta.is_file() { return false; }
    if path.extension().and_then(|x| x.to_str()).is_some_and(|x|
        ["appimage", "sh", "desktop", "exe"].iter().any(|e| x.eq_ignore_ascii_case(e))) { return true; }
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; meta.permissions().mode() & 0o111 != 0 }
    #[cfg(not(unix))]
    { false }
}

// Bind a listed program row to the exact file version (and parsed `.desktop`
// definition/digest) observed when the snapshot was captured. Reopening by
// path alone would let a same-name replacement inherit the old label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProgramSourceVersion {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    object: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl ProgramSourceVersion {
    fn of(meta: &std::fs::Metadata) -> Option<Self> {
        if !meta.is_file() || local::is_symlink_or_reparse(meta) {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            object: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        })
    }
}

enum DesktopLoadOutcome {
    Loaded(DesktopProgram, ProgramSourceVersion, [u8; 32]),
    Skipped,
    IoError,
}

fn load_desktop_outcome(path: &Path) -> DesktopLoadOutcome {
    // The caller has validated the canonical target. Never read a stream,
    // device or unbounded file, including if a file was swapped after listing.
    const MAX: u64 = 128 * 1024;
    let sym_meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(_) => return DesktopLoadOutcome::IoError,
    };
    if !sym_meta.is_file() || local::is_symlink_or_reparse(&sym_meta) {
        return DesktopLoadOutcome::Skipped;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut f = match opts.open(path) {
        Ok(file) => file,
        Err(_) => return DesktopLoadOutcome::IoError,
    };
    let meta = match f.metadata() {
        Ok(meta) => meta,
        Err(_) => return DesktopLoadOutcome::IoError,
    };
    if !meta.is_file() || meta.len() > MAX {
        return DesktopLoadOutcome::Skipped;
    }
    let Some(version) = ProgramSourceVersion::of(&meta) else {
        return DesktopLoadOutcome::IoError;
    };
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(16 * 1024));
    if (&mut f).take(MAX + 1).read_to_end(&mut bytes).is_err() {
        return DesktopLoadOutcome::IoError;
    }
    if bytes.len() > MAX as usize {
        return DesktopLoadOutcome::Skipped;
    }
    let after = f.metadata().ok().as_ref().and_then(ProgramSourceVersion::of);
    let at_path = std::fs::symlink_metadata(path)
        .ok()
        .as_ref()
        .and_then(ProgramSourceVersion::of);
    if bytes.len() as u64 != version.len || after != Some(version) || at_path != Some(version) {
        return DesktopLoadOutcome::IoError;
    }
    let Ok(raw) = String::from_utf8(bytes) else {
        return DesktopLoadOutcome::Skipped;
    };
    let mut hash = [0u8; 32];
    hash.copy_from_slice(Sha256::digest(raw.as_bytes()).as_slice());
    let Some(mut app) = parse_desktop_program(&raw) else {
        return DesktopLoadOutcome::Skipped;
    };
    // Preserve symlink spelling for multicall binaries; validate both names.
    let valid = |p: &Path| {
        p.is_absolute()
            && !is_denied_cover_path(p)
            && std::fs::canonicalize(p).is_ok_and(|real| !is_denied_cover_path(&real) && real.is_file())
    };
    if !app.exe.is_absolute() {
        let Some(path_var) = std::env::var_os("PATH") else {
            return DesktopLoadOutcome::Skipped;
        };
        let Some(found) = std::env::split_paths(&path_var)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(&app.exe))
            .find(|p| valid(p))
        else {
            return DesktopLoadOutcome::Skipped;
        };
        app.exe = found;
    }
    if valid(&app.exe) {
        DesktopLoadOutcome::Loaded(app, version, hash)
    } else {
        DesktopLoadOutcome::Skipped
    }
}

fn load_desktop(path: &Path) -> Option<DesktopProgram> {
    match load_desktop_outcome(path) {
        DesktopLoadOutcome::Loaded(app, _, _) => Some(app),
        DesktopLoadOutcome::Skipped | DesktopLoadOutcome::IoError => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProgramItemProof {
    resolved_path: PathBuf,
    program: DesktopProgram,
    version: ProgramSourceVersion,
    desktop_sha256: Option<[u8; 32]>,
    shadowing_catalogs: Vec<PathBuf>,
}

enum ProgramItemLoad {
    Loaded(ProgramItemProof),
    Skipped,
    IoError,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProgramSource {
    File { root: PathBuf, path: PathBuf },
    Installed { catalog: PathBuf, entry: PathBuf },
}

impl ProgramSource {
    fn path(&self) -> &Path {
        match self {
            Self::File { path, .. } => path,
            Self::Installed { entry, .. } => entry,
        }
    }

    fn load_proof(&self, shadowing_catalogs: &[PathBuf]) -> ProgramItemLoad {
        match self {
            Self::File { root, path } => {
                let canon = match program_file_path_classified(path, root) {
                    ProgramPathCheck::Valid(canon) => canon,
                    ProgramPathCheck::Excluded => return ProgramItemLoad::Skipped,
                    ProgramPathCheck::IoError => return ProgramItemLoad::IoError,
                };
                if canon.extension().is_some_and(|x| x.eq_ignore_ascii_case("desktop")) {
                    return match load_desktop_outcome(&canon) {
                        DesktopLoadOutcome::Loaded(program, version, hash) => {
                            ProgramItemLoad::Loaded(ProgramItemProof {
                                resolved_path: canon,
                                program,
                                version,
                                desktop_sha256: Some(hash),
                                shadowing_catalogs: Vec::new(),
                            })
                        }
                        DesktopLoadOutcome::Skipped => ProgramItemLoad::Skipped,
                        DesktopLoadOutcome::IoError => ProgramItemLoad::IoError,
                    };
                }
                let meta = match std::fs::symlink_metadata(&canon) {
                    Ok(meta) => meta,
                    Err(_) => return ProgramItemLoad::IoError,
                };
                if !program_file_type(&canon, &meta) {
                    return ProgramItemLoad::Skipped;
                }
                let Some(version) = ProgramSourceVersion::of(&meta) else {
                    return ProgramItemLoad::IoError;
                };
                let Some(stem) = canon.file_stem().and_then(|s| s.to_str()) else {
                    return ProgramItemLoad::Skipped;
                };
                ProgramItemLoad::Loaded(ProgramItemProof {
                    resolved_path: canon.clone(),
                    program: DesktopProgram {
                        name: stem.to_owned(),
                        exe: canon,
                        args: vec![],
                    },
                    version,
                    desktop_sha256: None,
                    shadowing_catalogs: Vec::new(),
                })
            }
            Self::Installed { catalog, entry } => {
                if entry.parent() != Some(catalog)
                    || !entry.extension().is_some_and(|x| x.eq_ignore_ascii_case("desktop"))
                {
                    return ProgramItemLoad::Skipped;
                }
                if !shadowing_catalogs.is_empty() {
                    let Some(file_name) = entry.file_name() else {
                        return ProgramItemLoad::Skipped;
                    };
                    let shadowed = shadowing_catalogs.iter().any(|higher| {
                        !matches!(
                            std::fs::symlink_metadata(higher.join(file_name)),
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound
                        )
                    });
                    if shadowed {
                        return ProgramItemLoad::Skipped;
                    }
                }
                // Flatpak exports use symlinks to the application checkout.
                let path = match std::fs::canonicalize(entry) {
                    Ok(path) => path,
                    Err(_) => return ProgramItemLoad::IoError,
                };
                let flatpak = catalog == Path::new("/var/lib/flatpak/exports/share/applications")
                    && path.starts_with("/var/lib/flatpak/app");
                if (!flatpak && !path.starts_with(catalog)) || is_denied_cover_path(&path) {
                    return ProgramItemLoad::Skipped;
                }
                match load_desktop_outcome(&path) {
                    DesktopLoadOutcome::Loaded(program, version, hash) => {
                        ProgramItemLoad::Loaded(ProgramItemProof {
                            resolved_path: path,
                            program,
                            version,
                            desktop_sha256: Some(hash),
                            shadowing_catalogs: shadowing_catalogs.to_vec(),
                        })
                    }
                    DesktopLoadOutcome::Skipped => ProgramItemLoad::Skipped,
                    DesktopLoadOutcome::IoError => ProgramItemLoad::IoError,
                }
            }
        }
    }

    fn choice(&self) -> Option<DesktopProgram> {
        match self {
            Self::File { root, path } => {
                let path = program_file_path(path, root)?;
                if !program_file_type(&path, &std::fs::metadata(&path).ok()?) { return None; }
                if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("desktop")) { return load_desktop(&path); }
                Some(DesktopProgram { name: path.file_stem()?.to_str()?.to_owned(), exe: path, args: vec![] })
            }
            Self::Installed { catalog, entry } => {
                if entry.parent() != Some(catalog) || !entry.extension()?.eq_ignore_ascii_case("desktop") { return None; }
                // Flatpak exports use symlinks to the application checkout.
                let path = std::fs::canonicalize(entry).ok()?;
                let flatpak = catalog == Path::new("/var/lib/flatpak/exports/share/applications")
                    && path.starts_with("/var/lib/flatpak/app");
                if (!flatpak && !path.starts_with(catalog)) || is_denied_cover_path(&path) { return None; }
                load_desktop(&path)
            }
        }
    }
}

impl ProgramItemProof {
    fn verify(&self, source: &ProgramSource) -> Option<DesktopProgram> {
        match source.load_proof(&self.shadowing_catalogs) {
            ProgramItemLoad::Loaded(fresh) if fresh == *self => Some(fresh.program),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProgramRow { Folder(PathBuf), Item(ProgramSource) }

impl ProgramRow {
    fn path(&self) -> &Path {
        match self {
            Self::Folder(path) => path,
            Self::Item(source) => source.path(),
        }
    }
}

fn program_entry_id(instance: u64, revision: u64, row: &ProgramRow) -> Id {
    Id::unique(("bp-program-entry", instance, revision, row))
}

#[cfg(test)]
fn order_program_rows(rows: &mut [(String, ProgramRow)]) -> Vec<Option<(String, String)>> {
    let is_item = |row: &ProgramRow| matches!(row, ProgramRow::Item(_));
    rows.sort_by_cached_key(|(name, row)| (is_item(row), name.to_lowercase(), row.path().to_path_buf()));
    let mut titles = Vec::with_capacity(rows.len());
    for group in rows.chunk_by(|(a, row_a), (b, row_b)|
        is_item(row_a) == is_item(row_b) && same_display_name(a, b))
    {
        for (i, (name, row)) in group.iter().enumerate() {
            titles.push((group.len() > 1).then(|| {
                // Prefix the ordinal so even an elided long CJK name differs.
                // The right-hand text is the actual catalog/file basename,
                // not executable contents, arguments, or a matching key.
                let source = row.path().file_name().and_then(|name| name.to_str())
                    .filter(|name| !name.chars().any(char::is_control))
                    .unwrap_or_default();
                (format!("#{} · {name}", i + 1), source.to_owned())
            }));
        }
    }
    titles
}

fn order_program_entries(entries: &mut [ProgramEntry]) -> Vec<Option<(String, String)>> {
    let is_item = |row: &ProgramRow| matches!(row, ProgramRow::Item(_));
    entries.sort_by_cached_key(|entry| (
        is_item(&entry.row),
        entry.name.to_lowercase(),
        entry.row.path().to_path_buf(),
    ));
    let mut titles = Vec::with_capacity(entries.len());
    for group in entries.chunk_by(|a, b|
        is_item(&a.row) == is_item(&b.row) && same_display_name(&a.name, &b.name))
    {
        for (i, entry) in group.iter().enumerate() {
            titles.push((group.len() > 1).then(|| {
                let source = entry.row.path().file_name().and_then(|name| name.to_str())
                    .filter(|name| !name.chars().any(char::is_control))
                    .unwrap_or_default();
                (format!("#{} · {}", i + 1, entry.name), source.to_owned())
            }));
        }
    }
    titles
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProgramCatalogTarget {
    Installed { catalogs: Option<Vec<PathBuf>> },
    Roots { custom: Option<Vec<PathBuf>> },
    Directory { root: PathBuf, dir: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgramSnapshotStatus {
    /// Complete scan finished with zero errors and zero matching entries.
    Empty,
    /// Complete scan finished with zero errors and at least one entry.
    Ready,
    /// Bounded scan stopped at the configured limit and/or encountered I/O errors.
    Incomplete { truncated: bool, errors: usize },
    /// Root, directory, or catalog is missing, unreadable, invalid, or unsupported.
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgramEmptyState {
    Loading,
    Empty,
    Unavailable,
    Incomplete,
}

impl ProgramEmptyState {
    fn presentation(self) -> (&'static str, &'static str) {
        match self {
            Self::Loading => (icons::REFRESH, t!("Loading…")),
            Self::Empty => (icons::FOLDER, t!("No results")),
            Self::Unavailable => (icons::WARNING, t!("Unavailable")),
            Self::Incomplete => (icons::WARNING, t!("Incomplete")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProgramRowGestureTarget {
    instance: u64,
    revision: u64,
    row: ProgramRow,
    proof: Option<ProgramItemProof>,
}

#[derive(Clone)]
struct ProgramEntry {
    name: String,
    row: ProgramRow,
    proof: Option<ProgramItemProof>,
    gesture: Option<PickerGesture<ProgramRowGestureTarget>>,
}

struct ProgramScanResult {
    instance: u64,
    revision: u64,
    target: ProgramCatalogTarget,
    status: ProgramSnapshotStatus,
    discovered_roots: Option<Vec<PathBuf>>,
    entries: Vec<ProgramEntry>,
    disambiguated: Vec<Option<(String, String)>>,
}

struct ProgramSnapshot {
    instance: u64,
    revision: u64,
    target: ProgramCatalogTarget,
    status: ProgramSnapshotStatus,
    entries: Vec<ProgramEntry>,
    disambiguated: Vec<Option<(String, String)>>,
}

struct PendingProgramScan {
    instance: u64,
    revision: u64,
    target: ProgramCatalogTarget,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    result: std::sync::Arc<std::sync::Mutex<Option<ProgramScanResult>>>,
}

impl Drop for PendingProgramScan {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Release);
    }
}

enum ProgramScanDriver {
    Async(tokio::runtime::Handle, egui::Context),
    #[cfg(test)]
    Sync,
    #[cfg(test)]
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgramFocusOutcome {
    Preserved(Id),
    Fallback(Id),
}

fn scan_program_catalog(
    instance: u64,
    revision: u64,
    target: ProgramCatalogTarget,
    limits: ProgramScanLimits,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<ProgramScanResult> {
    use std::sync::atomic::Ordering;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let mut entries: Vec<ProgramEntry> = Vec::new();
    let mut discovered_roots: Option<Vec<PathBuf>> = None;
    let status = match &target {
        ProgramCatalogTarget::Installed { catalogs } => {
            let Some(catalogs) = catalogs.as_ref().filter(|list| !list.is_empty()) else {
                return Some(ProgramScanResult {
                    instance,
                    revision,
                    target,
                    status: ProgramSnapshotStatus::Unavailable,
                    discovered_roots: None,
                    entries: Vec::new(),
                    disambiguated: Vec::new(),
                });
            };
            let mut seen = std::collections::HashSet::new();
            let mut readable_catalogs = 0usize;
            let mut errors = 0usize;
            let mut inspected = 0usize;
            let mut truncated = false;
            for (catalog_idx, catalog) in catalogs.iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                if !catalog.is_absolute() || is_denied_cover_path(catalog) {
                    errors += 1;
                    continue;
                }
                match std::fs::symlink_metadata(catalog) {
                    Ok(meta) if meta.is_dir() => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    _ => {
                        errors += 1;
                        continue;
                    }
                }
                if std::fs::canonicalize(catalog).ok().as_ref() != Some(catalog) {
                    errors += 1;
                    continue;
                }
                let files = match std::fs::read_dir(catalog) {
                    Ok(rd) => {
                        readable_catalogs += 1;
                        rd
                    }
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                let shadowing = &catalogs[..catalog_idx];
                for entry_res in files {
                    if cancel.load(Ordering::Acquire) {
                        return None;
                    }
                    if inspected >= limits.max_entries {
                        truncated = true;
                        break;
                    }
                    inspected += 1;
                    let e = match entry_res {
                        Ok(e) => e,
                        Err(_) => {
                            errors += 1;
                            continue;
                        }
                    };
                    let path = e.path();
                    if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("desktop"))
                        || !seen.insert(e.file_name())
                    {
                        continue;
                    }
                    let source = ProgramSource::Installed {
                        catalog: catalog.clone(),
                        entry: path,
                    };
                    match source.load_proof(shadowing) {
                        ProgramItemLoad::Loaded(proof) => {
                            if entries.len() >= limits.max_rows {
                                truncated = true;
                                break;
                            }
                            entries.push(ProgramEntry {
                                name: proof.program.name.clone(),
                                row: ProgramRow::Item(source),
                                proof: Some(proof),
                                gesture: None,
                            });
                        }
                        ProgramItemLoad::Skipped => {}
                        ProgramItemLoad::IoError => {
                            errors += 1;
                        }
                    }
                }
                if truncated {
                    break;
                }
            }
            if readable_catalogs == 0 {
                ProgramSnapshotStatus::Unavailable
            } else if truncated || errors > 0 {
                ProgramSnapshotStatus::Incomplete { truncated, errors }
            } else if entries.is_empty() {
                ProgramSnapshotStatus::Empty
            } else {
                ProgramSnapshotStatus::Ready
            }
        }
        ProgramCatalogTarget::Directory { root, dir } => {
            let valid = match program_file_path_classified(dir, root) {
                ProgramPathCheck::Valid(valid) => valid,
                ProgramPathCheck::Excluded | ProgramPathCheck::IoError => {
                    return Some(ProgramScanResult {
                        instance,
                        revision,
                        target,
                        status: ProgramSnapshotStatus::Unavailable,
                        discovered_roots: None,
                        entries: Vec::new(),
                        disambiguated: Vec::new(),
                    });
                }
            };
            let files = match std::fs::read_dir(&valid) {
                Ok(rd) => rd,
                Err(_) => {
                    return Some(ProgramScanResult {
                        instance,
                        revision,
                        target,
                        status: ProgramSnapshotStatus::Unavailable,
                        discovered_roots: None,
                        entries: Vec::new(),
                        disambiguated: Vec::new(),
                    });
                }
            };
            let mut errors = 0usize;
            let mut inspected = 0usize;
            let mut truncated = false;
            for entry_res in files {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                if inspected >= limits.max_entries {
                    truncated = true;
                    break;
                }
                inspected += 1;
                let e = match entry_res {
                    Ok(e) => e,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.chars().any(char::is_control) {
                    continue;
                }
                let path = match program_file_path_classified(&e.path(), root) {
                    ProgramPathCheck::Valid(path) => path,
                    ProgramPathCheck::Excluded => continue,
                    ProgramPathCheck::IoError => {
                        errors += 1;
                        continue;
                    }
                };
                let meta = match std::fs::metadata(&path) {
                    Ok(meta) => meta,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                if meta.is_dir() {
                    if entries.len() >= limits.max_rows {
                        truncated = true;
                        break;
                    }
                    entries.push(ProgramEntry {
                        name,
                        row: ProgramRow::Folder(path),
                        proof: None,
                        gesture: None,
                    });
                } else if program_file_type(&path, &meta) {
                    let source = ProgramSource::File {
                        root: root.clone(),
                        path,
                    };
                    match source.load_proof(&[]) {
                        ProgramItemLoad::Loaded(proof) => {
                            if entries.len() >= limits.max_rows {
                                truncated = true;
                                break;
                            }
                            entries.push(ProgramEntry {
                                name,
                                row: ProgramRow::Item(source),
                                proof: Some(proof),
                                gesture: None,
                            });
                        }
                        ProgramItemLoad::Skipped => {}
                        ProgramItemLoad::IoError => {
                            errors += 1;
                        }
                    }
                }
            }
            if truncated || errors > 0 {
                ProgramSnapshotStatus::Incomplete { truncated, errors }
            } else if entries.is_empty() {
                ProgramSnapshotStatus::Empty
            } else {
                ProgramSnapshotStatus::Ready
            }
        }
        ProgramCatalogTarget::Roots { custom } => {
            let (candidates, strict_missing) = match custom {
                Some(list) => (list.clone(), true),
                None => {
                    let mut list: Vec<_> = program_home().into_iter().collect();
                    if cfg!(target_os = "linux") {
                        list.extend(["/run/media", "/mnt", "/opt"].map(PathBuf::from));
                    }
                    (list, false)
                }
            };
            let mut valid_roots = Vec::new();
            let mut errors = 0usize;
            let mut truncated = false;
            for path in candidates {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                if !path.is_absolute() || is_denied_cover_path(&path) {
                    errors += 1;
                    continue;
                }
                match std::fs::symlink_metadata(&path) {
                    Err(err) if !strict_missing && err.kind() == std::io::ErrorKind::NotFound => {
                        continue;
                    }
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                    Ok(meta) if local::is_symlink_or_reparse(&meta) || !meta.is_dir() => {
                        if strict_missing {
                            errors += 1;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                if !strict_missing
                    && path.ancestors().any(|a| {
                        std::fs::symlink_metadata(a)
                            .map_or(true, |m| local::is_symlink_or_reparse(&m))
                    })
                {
                    errors += 1;
                    continue;
                }
                let Ok(root) = std::fs::canonicalize(&path) else {
                    errors += 1;
                    continue;
                };
                if root.parent().is_none() || !root.is_dir() || is_denied_cover_path(&root) {
                    errors += 1;
                    continue;
                }
                if std::fs::read_dir(&root).is_err() {
                    errors += 1;
                    continue;
                }
                if !valid_roots.contains(&root) {
                    if entries.len() >= limits.max_rows {
                        truncated = true;
                        break;
                    }
                    entries.push(ProgramEntry {
                        name: root.display().to_string(),
                        row: ProgramRow::Folder(root.clone()),
                        proof: None,
                        gesture: None,
                    });
                    valid_roots.push(root);
                }
            }
            discovered_roots = Some(valid_roots);
            if entries.is_empty() {
                ProgramSnapshotStatus::Unavailable
            } else if truncated || errors > 0 {
                ProgramSnapshotStatus::Incomplete { truncated, errors }
            } else {
                ProgramSnapshotStatus::Ready
            }
        }
    };
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let disambiguated = order_program_entries(&mut entries);
    Some(ProgramScanResult {
        instance,
        revision,
        target,
        status,
        discovered_roots,
        entries,
        disambiguated,
    })
}

struct ProgramBrowser {
    installed: bool,
    installed_catalogs: Option<Vec<PathBuf>>,
    roots: Vec<PathBuf>,
    roots_override: Option<Vec<PathBuf>>,
    directory: Option<(PathBuf, PathBuf)>, // (active root, directory), None = listed roots.
    snapshot: Option<ProgramSnapshot>,
    pending: Option<PendingProgramScan>,
    limits: ProgramScanLimits,
    instance: u64,
    revision: u64,
    driver: ProgramScanDriver,
    focused_row: Option<(ProgramRow, Option<ProgramItemProof>)>,
    preserve_focus: Option<(ProgramRow, Option<ProgramItemProof>)>,
    fallback_focus: Id,
    pending_reveal: Option<Id>,
}

impl ProgramBrowser {
    fn open(runtime: tokio::runtime::Handle, wake: egui::Context) -> Self {
        let installed = cfg!(target_os = "linux");
        let mut this = Self {
            installed,
            installed_catalogs: default_installed_catalogs(),
            roots: Vec::new(),
            roots_override: None,
            directory: None,
            snapshot: None,
            pending: None,
            limits: ProgramScanLimits::default(),
            instance: next_program_browser_instance(),
            revision: 0,
            driver: ProgramScanDriver::Async(runtime, wake),
            focused_row: None,
            preserve_focus: None,
            fallback_focus: program_mode_id(installed),
            pending_reveal: None,
        };
        let _ = this.start_scan(false, program_mode_id(installed));
        this
    }

    #[cfg(test)]
    fn new_with_driver(
        installed: bool,
        installed_catalogs: Option<Vec<PathBuf>>,
        roots: Vec<PathBuf>,
        limits: ProgramScanLimits,
        driver: ProgramScanDriver,
    ) -> Self {
        Self {
            installed,
            installed_catalogs,
            roots: roots.clone(),
            roots_override: Some(roots),
            directory: None,
            snapshot: None,
            pending: None,
            limits,
            instance: next_program_browser_instance(),
            revision: 0,
            driver,
            focused_row: None,
            preserve_focus: None,
            fallback_focus: program_mode_id(installed),
            pending_reveal: None,
        }
    }

    #[cfg(test)]
    fn new_sync_files(roots: Vec<PathBuf>) -> Self {
        Self::new_with_driver(false, None, roots, ProgramScanLimits::default(), ProgramScanDriver::Sync)
    }

    fn current_target(&self) -> ProgramCatalogTarget {
        if self.installed {
            ProgramCatalogTarget::Installed {
                catalogs: self.installed_catalogs.clone(),
            }
        } else if let Some((root, dir)) = &self.directory {
            ProgramCatalogTarget::Directory {
                root: root.clone(),
                dir: dir.clone(),
            }
        } else {
            ProgramCatalogTarget::Roots {
                custom: self.roots_override.clone(),
            }
        }
    }

    fn is_scanning(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    fn entries(&self) -> &[ProgramEntry] {
        self.snapshot.as_ref().map_or(&[], |snap| snap.entries.as_slice())
    }

    #[cfg(test)]
    fn status(&self) -> Option<ProgramSnapshotStatus> {
        self.snapshot.as_ref().map(|snap| snap.status)
    }

    fn inline_status_banner(&self) -> Option<(&'static str, &'static str)> {
        let snap = self.snapshot.as_ref()?;
        if snap.entries.is_empty() {
            return None;
        }
        if self.is_scanning() {
            Some((icons::REFRESH, t!("Loading…")))
        } else if matches!(
            snap.status,
            ProgramSnapshotStatus::Incomplete { truncated, errors } if truncated || errors > 0
        ) {
            Some((icons::WARNING, t!("Incomplete")))
        } else {
            None
        }
    }

    fn empty_state(&self) -> Option<ProgramEmptyState> {
        let Some(snap) = &self.snapshot else {
            return Some(ProgramEmptyState::Loading);
        };
        if !snap.entries.is_empty() {
            return None;
        }
        if self.is_scanning() {
            return Some(ProgramEmptyState::Loading);
        }
        Some(match snap.status {
            ProgramSnapshotStatus::Unavailable => ProgramEmptyState::Unavailable,
            ProgramSnapshotStatus::Incomplete { truncated, errors } if truncated || errors > 0 => {
                ProgramEmptyState::Incomplete
            }
            ProgramSnapshotStatus::Empty
            | ProgramSnapshotStatus::Ready
            | ProgramSnapshotStatus::Incomplete { .. } => ProgramEmptyState::Empty,
        })
    }

    fn select_mode(&mut self, installed: bool) -> Option<ProgramFocusOutcome> {
        let same_mode = self.installed == installed;
        self.installed = installed;
        self.start_scan(same_mode, program_mode_id(installed))
    }

    fn refresh(&mut self, fallback: Id) -> Option<ProgramFocusOutcome> {
        self.start_scan(true, fallback)
    }

    fn refresh_after_change(&mut self, fallback: Id) -> Option<ProgramFocusOutcome> {
        self.start_scan(false, fallback)
    }

    fn enter(&mut self, path: &Path) -> bool {
        let root = if let Some((root, _)) = &self.directory {
            root
        } else {
            let Some(root) = self.roots.iter().find(|r| r.as_path() == path) else {
                return false;
            };
            root
        };
        let root = root.clone();
        let Some(dir) = program_file_path(path, &root).filter(|p| p.is_dir()) else {
            return false;
        };
        self.directory = Some((root, dir));
        let _ = self.start_scan(false, program_mode_id(false));
        true
    }

    fn up(&mut self) -> bool {
        if self.installed {
            return false;
        }
        let Some((root, dir)) = self.directory.take() else {
            return false;
        };
        if dir != root
            && let Some(parent) = dir.parent().and_then(|p| program_file_path(p, &root))
        {
            self.directory = Some((root, parent));
        }
        let _ = self.start_scan(false, program_mode_id(false));
        true
    }

    fn start_scan(
        &mut self,
        preserve_same_target: bool,
        fallback: Id,
    ) -> Option<ProgramFocusOutcome> {
        self.pending = None;
        self.revision = self.revision.wrapping_add(1);
        self.pending_reveal = None;
        self.fallback_focus = fallback;
        let target = self.current_target();
        let same_target = preserve_same_target
            && self.snapshot.as_ref().is_some_and(|snap| snap.target == target);
        if same_target {
            self.preserve_focus = self.focused_row.clone();
            if let Some(snap) = &mut self.snapshot {
                for entry in &mut snap.entries {
                    entry.gesture = None;
                }
            }
        } else {
            self.snapshot = None;
            self.focused_row = None;
            self.preserve_focus = None;
        }
        let instance = self.instance;
        let revision = self.revision;
        let limits = self.limits;
        match &self.driver {
            ProgramScanDriver::Async(rt, wake) => {
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let result = std::sync::Arc::new(std::sync::Mutex::new(None));
                let job_cancel = std::sync::Arc::clone(&cancel);
                let job_result = std::sync::Arc::clone(&result);
                let job_target = target.clone();
                let wake = wake.clone();
                self.pending = Some(PendingProgramScan {
                    instance,
                    revision,
                    target,
                    cancel,
                    result,
                });
                rt.spawn_blocking(move || {
                    if let Some(scanned) =
                        scan_program_catalog(instance, revision, job_target, limits, &job_cancel)
                        && !job_cancel.load(std::sync::atomic::Ordering::Acquire)
                    {
                        if let Ok(mut slot) = job_result.lock() {
                            *slot = Some(scanned);
                        }
                        wake.request_repaint();
                    }
                });
                None
            }
            #[cfg(test)]
            ProgramScanDriver::Sync => {
                let cancel = std::sync::atomic::AtomicBool::new(false);
                scan_program_catalog(instance, revision, target, limits, &cancel)
                    .and_then(|scanned| self.apply_scan_result(scanned))
            }
            #[cfg(test)]
            ProgramScanDriver::Manual => {
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let result = std::sync::Arc::new(std::sync::Mutex::new(None));
                self.pending = Some(PendingProgramScan {
                    instance,
                    revision,
                    target,
                    cancel,
                    result,
                });
                None
            }
        }
    }

    fn poll_scan(&mut self) -> Option<ProgramFocusOutcome> {
        let finished = {
            let pending = self.pending.as_ref()?;
            let mut guard = pending.result.try_lock().ok()?;
            guard.take()
        };
        let result = finished?;
        let pending = self.pending.take()?;
        if result.instance != self.instance
            || result.revision != self.revision
            || result.target != self.current_target()
            || pending.instance != self.instance
            || pending.revision != self.revision
            || pending.target != result.target
        {
            return None;
        }
        self.apply_scan_result(result)
    }

    fn apply_scan_result(&mut self, result: ProgramScanResult) -> Option<ProgramFocusOutcome> {
        if result.instance != self.instance
            || result.revision != self.revision
            || result.target != self.current_target()
        {
            return None;
        }
        if self.pending.as_ref().is_some_and(|p| p.revision == result.revision) {
            self.pending = None;
        }
        if let Some(roots) = result.discovered_roots {
            self.roots = roots;
        }
        let preserved = self.preserve_focus.take();
        let snapshot = ProgramSnapshot {
            instance: result.instance,
            revision: result.revision,
            target: result.target,
            status: result.status,
            entries: result.entries,
            disambiguated: result.disambiguated,
        };
        let outcome = if let Some((want_row, want_proof)) = preserved
            && let Some(surviving) = snapshot
                .entries
                .iter()
                .find(|entry| entry.row == want_row && entry.proof == want_proof)
        {
            let id = program_entry_id(snapshot.instance, snapshot.revision, &surviving.row);
            self.focused_row = Some((surviving.row.clone(), surviving.proof.clone()));
            self.pending_reveal = Some(id);
            ProgramFocusOutcome::Preserved(id)
        } else {
            self.focused_row = None;
            self.pending_reveal = None;
            ProgramFocusOutcome::Fallback(self.fallback_focus)
        };
        self.snapshot = Some(snapshot);
        Some(outcome)
    }
}

#[cfg(test)]
mod w37_program_tests {
    use super::*;

    #[test]
    fn desktop_splits_exec_without_spawning_or_losing_flatpak_identity() {
        let app = parse_desktop_program("[Desktop Entry]\nType=Application\nName=Big Game\nExec=\"/opt/Big Game/run\" --title \"Game Two\" %U %f 100%%\n[Desktop Action Play]\nExec=/wrong").unwrap();
        assert_eq!(app.name, "Big Game");
        assert_eq!(app.exe, Path::new("/opt/Big Game/run"));
        assert_eq!(app.args, ["--title", "Game Two", "100%"]);
        let app = parse_desktop_program("[Desktop Entry]\nName=Deck\nExec=flatpak run org.example.Deck %u\n").unwrap();
        assert_eq!(app.args, ["run", "org.example.Deck"]);
        assert_eq!(shell_words(&program_args(&app.args)), app.args);
        let mixed = vec!["".to_owned(), "a \"double\" and 'single' #".into(), "two words".into()];
        assert_eq!(shell_words(&program_args(&mixed)), mixed);
        for line in ["Hidden=true", "NoDisplay=TRUE", "Type=Link"] {
            assert!(parse_desktop_program(&format!("[Desktop Entry]\nName=A\nExec=run %u\n{line}")).is_none());
        }
        for raw in ["\"not balanced", "%u", "relative/exec %f", "/proc/self/exe", "/bin/run %Z", "/bin/run %%command%%"] {
            assert!(parse_desktop_program(&format!("[Desktop Entry]\nName=A\nExec={raw}")).is_none());
        }
    }

    #[test]
    fn files_root_parent_selection_revalidation_and_private_vdf() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let games = root.join("Games");
        std::fs::create_dir(&games).unwrap();
        let file = games.join("Game.AppImage");
        let private = games.join("shortcuts.vdf");
        std::fs::write(&file, b"synthetic fixture").unwrap();
        std::fs::write(&private, b"untouched").unwrap();
        std::fs::write(games.join("notes.txt"), b"readme").unwrap();
        for denied in ["/sys/class", "/proc/self", "/dev/null", "/etc/passwd", "/run/vela-npu/power"] {
            assert!(is_denied_cover_path(Path::new(denied)));
        }
        let mut b = ProgramBrowser::new_sync_files(vec![root.clone()]);
        let _ = b.refresh(program_mode_id(false));
        assert_eq!(b.entries().len(), 1);
        assert!(b.enter(&root)); assert!(b.enter(&games)); assert!(b.directory.is_some());
        assert!(!b.enter(root.parent().unwrap()));
        let names: Vec<_> = b.entries().iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"Game.AppImage") && !names.contains(&"shortcuts.vdf") && !names.contains(&"notes.txt"));
        let source = b.entries().iter().find_map(|e| if let ProgramRow::Item(s) = &e.row { Some(s.clone()) } else { None }).unwrap();
        assert_eq!(source.choice().unwrap().exe, file);
        let sep = std::path::MAIN_SEPARATOR;
        let traversal = PathBuf::from(format!("{}{sep}..{sep}Games", games.display()));
        assert!(program_file_path(&traversal, &root).is_none());
        assert!(program_file_path(&private, &root).is_none());
        assert!(b.up()); assert_eq!(b.directory.as_ref().unwrap().1, root);
        assert!(b.up()); assert!(b.directory.is_none()); assert!(!b.up());
        std::fs::remove_file(&file).unwrap();
        assert!(source.choice().is_none());
        assert_eq!(std::fs::read(private).unwrap(), b"untouched");
        #[cfg(unix)] {
            std::os::unix::fs::symlink(root.parent().unwrap(), games.join("outside")).unwrap();
            assert!(program_file_path(&games.join("outside"), &root).is_none());
        }
    }

    #[test]
    fn invalid_desktop_and_missing_target_are_not_returned() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let bin = std::env::current_exe().unwrap();
        let path = root.join("game.desktop");
        let source = ProgramSource::File { root: root.clone(), path: path.clone() };
        // Test fixture is portable: escape the native Windows separators as required by Exec.
        let escaped = bin.to_str().unwrap().replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(&path, format!("[Desktop Entry]\nName=My Game\nExec=\"{escaped}\" --level 2 %U\n")).unwrap();
        let app = source.choice().unwrap();
        assert_eq!(app.exe, bin); assert_eq!(app.name, "My Game"); assert_eq!(app.args, ["--level", "2"]);
        std::fs::write(&path, "[Desktop Entry]\nHidden=true\nName=My Game\nExec=now-missing-aurora-executable\n").unwrap();
        assert!(source.choice().is_none());
    }
}

#[cfg(test)]
mod m29c_program_catalog_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn desktop_entry_text(name: &str, exe: &Path, args: &str) -> String {
        let escaped = exe.to_str().unwrap().replace('\\', "\\\\").replace('"', "\\\"");
        if args.is_empty() {
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec=\"{escaped}\"\n")
        } else {
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec=\"{escaped}\" {args}\n")
        }
    }

    #[test]
    fn m29c_distinguishes_known_empty_from_missing_unreadable_and_large_bounded_dirs() {
        assert_eq!(ProgramScanLimits::default().max_entries, PROGRAM_SCAN_MAX_ENTRIES);
        assert_eq!(ProgramScanLimits::default().max_rows, PROGRAM_SCAN_MAX_ROWS);

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let empty_dir = root.join("Empty");
        let vanish_dir = root.join("Vanish");
        let large_dir = root.join("Large");
        let noise_dir = root.join("NoiseOnly");
        let catalog_empty = root.join("CatalogEmpty");
        let catalog_missing = root.join("CatalogMissing");
        let catalog_not_dir = root.join("CatalogNotDir");
        for dir in [&empty_dir, &vanish_dir, &large_dir, &noise_dir, &catalog_empty] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(&catalog_not_dir, b"not a directory").unwrap();

        // Known empty Files dir -> Empty ("No results"), not Unavailable/Incomplete.
        let mut browser = ProgramBrowser::new_sync_files(vec![root.clone()]);
        let _ = browser.refresh(program_mode_id(false));
        assert_eq!(browser.status(), Some(ProgramSnapshotStatus::Ready));
        assert!(browser.enter(&root));
        assert!(browser.enter(&empty_dir));
        assert_eq!(browser.status(), Some(ProgramSnapshotStatus::Empty));
        assert_eq!(browser.empty_state(), Some(ProgramEmptyState::Empty));
        assert_eq!(browser.empty_state().unwrap().presentation().1, t!("No results"));

        // Missing Files dir (removed after entering) -> Unavailable, NOT Empty.
        assert!(browser.up());
        assert!(browser.enter(&vanish_dir));
        assert_eq!(browser.status(), Some(ProgramSnapshotStatus::Empty));
        std::fs::remove_dir(&vanish_dir).unwrap();
        let _ = browser.refresh(program_refresh_id());
        assert_eq!(browser.status(), Some(ProgramSnapshotStatus::Unavailable));
        assert_eq!(browser.empty_state(), Some(ProgramEmptyState::Unavailable));
        assert_eq!(browser.empty_state().unwrap().presentation().1, t!("Unavailable"));

        // Large Files dir hits bounded limits -> Incomplete with explicit banner.
        for i in 0..45 {
            std::fs::write(large_dir.join(format!("app-{i:03}.AppImage")), b"synthetic").unwrap();
        }
        let mut bounded = ProgramBrowser::new_with_driver(
            false,
            None,
            vec![root.clone()],
            ProgramScanLimits { max_entries: 32, max_rows: 12 },
            ProgramScanDriver::Sync,
        );
        let _ = bounded.refresh(program_mode_id(false));
        assert!(bounded.enter(&root));
        assert!(bounded.enter(&large_dir));
        assert_eq!(
            bounded.status(),
            Some(ProgramSnapshotStatus::Incomplete { truncated: true, errors: 0 })
        );
        assert_eq!(bounded.entries().len(), 12);
        assert_eq!(bounded.inline_status_banner().map(|(_, s)| s), Some(t!("Incomplete")));
        assert_eq!(bounded.empty_state(), None);

        // Large non-matching dir that hits max_entries with 0 rows -> Incomplete, NOT Empty!
        for i in 0..35 {
            std::fs::write(noise_dir.join(format!("note-{i:03}.txt")), b"text").unwrap();
        }
        assert!(bounded.up());
        assert!(bounded.enter(&noise_dir));
        assert!(bounded.entries().is_empty());
        assert_eq!(
            bounded.status(),
            Some(ProgramSnapshotStatus::Incomplete { truncated: true, errors: 0 })
        );
        assert_eq!(bounded.empty_state(), Some(ProgramEmptyState::Incomplete));
        assert_eq!(bounded.empty_state().unwrap().presentation().1, t!("Incomplete"));

        // Installed mode: unsupported (None), missing-only, known-empty, and partial error.
        let mut unsupported = ProgramBrowser::new_with_driver(
            true, None, vec![], ProgramScanLimits::default(), ProgramScanDriver::Sync,
        );
        let _ = unsupported.refresh(program_mode_id(true));
        assert_eq!(unsupported.status(), Some(ProgramSnapshotStatus::Unavailable));

        let mut missing_only = ProgramBrowser::new_with_driver(
            true,
            Some(vec![catalog_missing.clone()]),
            vec![],
            ProgramScanLimits::default(),
            ProgramScanDriver::Sync,
        );
        let _ = missing_only.refresh(program_mode_id(true));
        assert_eq!(missing_only.status(), Some(ProgramSnapshotStatus::Unavailable));

        let mut known_empty_installed = ProgramBrowser::new_with_driver(
            true,
            Some(vec![catalog_empty.clone(), catalog_missing.clone()]),
            vec![],
            ProgramScanLimits::default(),
            ProgramScanDriver::Sync,
        );
        let _ = known_empty_installed.refresh(program_mode_id(true));
        assert_eq!(known_empty_installed.status(), Some(ProgramSnapshotStatus::Empty));

        // One readable empty catalog + one invalid/unreadable catalog -> Incomplete, NOT Empty.
        let mut partial_installed = ProgramBrowser::new_with_driver(
            true,
            Some(vec![catalog_empty.clone(), catalog_not_dir]),
            vec![],
            ProgramScanLimits::default(),
            ProgramScanDriver::Sync,
        );
        let _ = partial_installed.refresh(program_mode_id(true));
        assert_eq!(
            partial_installed.status(),
            Some(ProgramSnapshotStatus::Incomplete { truncated: false, errors: 1 })
        );
        assert_eq!(partial_installed.empty_state(), Some(ProgramEmptyState::Incomplete));

        // Cancelled scan produces None without returning partial rows.
        let cancelled = AtomicBool::new(true);
        assert!(scan_program_catalog(
            1,
            1,
            ProgramCatalogTarget::Directory { root: root.clone(), dir: large_dir },
            ProgramScanLimits::default(),
            &cancelled,
        ).is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let unreadable = root.join("Unreadable");
            std::fs::create_dir(&unreadable).unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            let actually_unreadable = std::fs::read_dir(&unreadable).is_err();
            if actually_unreadable {
                let target = ProgramCatalogTarget::Directory { root: root.clone(), dir: unreadable.clone() };
                let res = scan_program_catalog(1, 1, target, ProgramScanLimits::default(), &AtomicBool::new(false)).unwrap();
                assert_eq!(res.status, ProgramSnapshotStatus::Unavailable);
                let cat_res = scan_program_catalog(
                    1,
                    1,
                    ProgramCatalogTarget::Installed { catalogs: Some(vec![catalog_empty, unreadable.clone()]) },
                    ProgramScanLimits::default(),
                    &AtomicBool::new(false),
                ).unwrap();
                assert_eq!(cat_res.status, ProgramSnapshotStatus::Incomplete { truncated: false, errors: 1 });
            }
            let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn m29c_desktop_replacement_before_first_selection_rejected_without_inheriting_old_label() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let user_cat = root.join("user-apps");
        let sys_cat = root.join("sys-apps");
        let files_dir = root.join("files-dir");
        for dir in [&user_cat, &sys_cat, &files_dir] {
            std::fs::create_dir(dir).unwrap();
        }
        let bin = std::env::current_exe().unwrap();
        let sys_desktop = sys_cat.join("game.desktop");
        std::fs::write(&sys_desktop, desktop_entry_text("Trusted Game", &bin, "--profile alpha")).unwrap();

        let mut browser = ProgramBrowser::new_with_driver(
            true,
            Some(vec![user_cat.clone(), sys_cat.clone()]),
            vec![root.clone()],
            ProgramScanLimits::default(),
            ProgramScanDriver::Sync,
        );
        let _ = browser.refresh(program_mode_id(true));
        assert_eq!(browser.entries().len(), 1);
        let (orig_source, orig_proof) = match (&browser.entries()[0].row, &browser.entries()[0].proof) {
            (ProgramRow::Item(src), Some(proof)) => (src.clone(), proof.clone()),
            _ => panic!("expected installed item with proof"),
        };
        assert_eq!(orig_proof.program.name, "Trusted Game");
        assert_eq!(orig_proof.program.args, ["--profile", "alpha"]);

        // Same-name replacement with different Exec args before first selection -> rejected!
        std::fs::write(&sys_desktop, desktop_entry_text("Trusted Game", &bin, "--profile tampered")).unwrap();
        assert!(orig_proof.verify(&orig_source).is_none());

        // Exercise the production action handler: must reject, leave draft.chosen=None, toast & refresh.
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut draft = CreateProgram { ctx: ctx.clone(), browser: Some(browser), ..Default::default() };
        let toast = apply_program_browser_action(
            &mut bp,
            &ctx,
            &mut draft,
            ProgramBrowserPick::Item(orig_source.clone(), orig_proof.clone()),
        );
        assert_eq!(toast, Some(t!("The shortcut list changed. Review it and select again.")));
        assert!(draft.chosen.is_none());
        assert!(draft.chosen_witness.is_none());
        assert!(draft.browser.is_some());

        // Refreshed browser now carries the new proof; replacing Name before selection also rejects.
        let refreshed = draft.browser.as_ref().unwrap();
        let new_proof = refreshed.entries()[0].proof.clone().unwrap();
        assert_eq!(new_proof.program.args, ["--profile", "tampered"]);
        std::fs::write(&sys_desktop, desktop_entry_text("Renamed App", &bin, "--profile tampered")).unwrap();
        assert!(new_proof.verify(&orig_source).is_none());

        // Refresh to accept Renamed App, then shadow it from higher-priority user_cat -> rejected!
        let _ = draft.browser.as_mut().unwrap().refresh(program_refresh_id());
        let renamed_proof = draft.browser.as_ref().unwrap().entries()[0].proof.clone().unwrap();
        assert_eq!(renamed_proof.program.name, "Renamed App");
        assert!(renamed_proof.verify(&orig_source).is_some());
        std::fs::write(user_cat.join("game.desktop"), desktop_entry_text("Shadow App", &bin, "--shadow")).unwrap();
        assert!(renamed_proof.verify(&orig_source).is_none());

        // Files mode `.desktop` replacement and `.AppImage` replacement before selection -> rejected!
        let local_desktop = files_dir.join("local.desktop");
        let local_img = files_dir.join("Runner.AppImage");
        std::fs::write(&local_desktop, desktop_entry_text("Local Original", &bin, "--one")).unwrap();
        std::fs::write(&local_img, b"original-payload").unwrap();
        let mut files_browser = ProgramBrowser::new_sync_files(vec![root.clone()]);
        let _ = files_browser.refresh(program_mode_id(false));
        assert!(files_browser.enter(&root));
        assert!(files_browser.enter(&files_dir));
        let (desk_src, desk_proof) = files_browser.entries().iter().find_map(|e| {
            (e.name == "local.desktop").then(|| match (&e.row, &e.proof) {
                (ProgramRow::Item(s), Some(p)) => (s.clone(), p.clone()),
                _ => panic!("expected desktop item"),
            })
        }).unwrap();
        let (img_src, img_proof) = files_browser.entries().iter().find_map(|e| {
            (e.name == "Runner.AppImage").then(|| match (&e.row, &e.proof) {
                (ProgramRow::Item(s), Some(p)) => (s.clone(), p.clone()),
                _ => panic!("expected file item"),
            })
        }).unwrap();
        assert!(desk_proof.verify(&desk_src).is_some());
        assert!(img_proof.verify(&img_src).is_some());
        std::fs::write(&local_desktop, desktop_entry_text("Local Replaced", &bin, "--two")).unwrap();
        std::fs::write(&local_img, b"replaced-with-different-size-payload").unwrap();
        assert!(desk_proof.verify(&desk_src).is_none());
        assert!(img_proof.verify(&img_src).is_none());
    }

    #[test]
    fn m29c_mode_aba_late_scan_cancellation_and_surviving_source_focus() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let cat = root.join("apps");
        std::fs::create_dir(&cat).unwrap();
        let bin = std::env::current_exe().unwrap();
        let desk_a = cat.join("a.desktop");
        let desk_b = cat.join("b.desktop");
        std::fs::write(&desk_a, desktop_entry_text("Same Title", &bin, "--id a")).unwrap();
        std::fs::write(&desk_b, desktop_entry_text("Same Title", &bin, "--id b")).unwrap();

        let mut browser = ProgramBrowser::new_with_driver(
            true,
            Some(vec![cat.clone()]),
            vec![root.clone()],
            ProgramScanLimits::default(),
            ProgramScanDriver::Manual,
        );

        // Mode A (Installed, rev 1)
        assert_eq!(browser.refresh(program_mode_id(true)), None);
        assert!(browser.is_scanning());
        assert_eq!(browser.empty_state(), Some(ProgramEmptyState::Loading));
        let rev_a1 = browser.revision;
        let target_a = browser.current_target();
        let cancel_a1 = std::sync::Arc::clone(&browser.pending.as_ref().unwrap().cancel);

        // Switch to Mode B (Files, rev 2) -> cancels A1 and clears old snapshot
        assert_eq!(browser.select_mode(false), None);
        assert!(cancel_a1.load(Ordering::Acquire));
        let rev_b = browser.revision;
        let target_b = browser.current_target();
        let cancel_b = std::sync::Arc::clone(&browser.pending.as_ref().unwrap().cancel);

        // Switch BACK to Mode A (Installed, rev 3 — Mode A-B-A) -> cancels B
        assert_eq!(browser.select_mode(true), None);
        assert!(cancel_b.load(Ordering::Acquire));
        let rev_a3 = browser.revision;
        assert!(rev_a3 > rev_b && rev_b > rev_a1);

        // Simulate late scan results from A1 (same instance & same target, stale rev!),
        // from B (wrong target & stale rev), and from a foreign browser instance.
        let fresh_flag = AtomicBool::new(false);
        let late_a1 = scan_program_catalog(
            browser.instance, rev_a1, target_a.clone(), browser.limits, &fresh_flag,
        ).unwrap();
        let late_b = scan_program_catalog(
            browser.instance, rev_b, target_b, browser.limits, &fresh_flag,
        ).unwrap();
        let foreign_instance = scan_program_catalog(
            browser.instance + 99, rev_a3, target_a.clone(), browser.limits, &fresh_flag,
        ).unwrap();
        assert_eq!(browser.apply_scan_result(late_a1), None);
        assert_eq!(browser.apply_scan_result(late_b), None);
        assert_eq!(browser.apply_scan_result(foreign_instance), None);
        assert!(browser.snapshot.is_none());

        // Apply current A3 snapshot -> accepted.
        let res_a3 = scan_program_catalog(
            browser.instance, rev_a3, target_a.clone(), browser.limits, &fresh_flag,
        ).unwrap();
        assert_eq!(
            browser.apply_scan_result(res_a3),
            Some(ProgramFocusOutcome::Fallback(program_mode_id(true)))
        );
        assert_eq!(browser.entries().len(), 2);

        // Focus exact source b.desktop, then reorder list & remove a.desktop, then same-mode refresh!
        let b_entry = browser.entries().iter().find(|e| e.row.path() == desk_b.as_path()).unwrap();
        let b_row = b_entry.row.clone();
        let b_proof = b_entry.proof.clone();
        let old_b_id = program_entry_id(browser.instance, rev_a3, &b_row);
        browser.focused_row = Some((b_row.clone(), b_proof.clone()));

        std::fs::remove_file(&desk_a).unwrap();
        std::fs::write(cat.join("00_new.desktop"), desktop_entry_text("AAA New", &bin, "--id 0")).unwrap();

        // Same-mode selection triggers explicit refresh!
        assert_eq!(browser.select_mode(true), None);
        let rev_a4 = browser.revision;
        assert_eq!(rev_a4, rev_a3 + 1);
        // Old same-target snapshot stays visible with Loading… banner while refreshing.
        assert_eq!(browser.inline_status_banner().map(|(_, s)| s), Some(t!("Loading…")));
        let res_a4 = scan_program_catalog(
            browser.instance, rev_a4, target_a.clone(), browser.limits, &fresh_flag,
        ).unwrap();
        let expected_b_id = program_entry_id(browser.instance, rev_a4, &b_row);
        assert_ne!(expected_b_id, old_b_id);
        assert_eq!(
            browser.apply_scan_result(res_a4),
            Some(ProgramFocusOutcome::Preserved(expected_b_id))
        );

        // Now replace b.desktop with a different definition (same name, same path, different args)
        // and refresh: focus MUST NOT stay attached to the replaced definition!
        std::fs::write(&desk_b, desktop_entry_text("Same Title", &bin, "--id replaced")).unwrap();
        assert_eq!(browser.refresh(program_refresh_id()), None);
        let rev_a5 = browser.revision;
        let res_a5 = scan_program_catalog(
            browser.instance, rev_a5, target_a, browser.limits, &fresh_flag,
        ).unwrap();
        assert_eq!(
            browser.apply_scan_result(res_a5),
            Some(ProgramFocusOutcome::Fallback(program_refresh_id()))
        );
    }

    #[test]
    fn m29c_held_a_late_scan_and_150pct_layout_never_open_different_item() {
        use egui::{Event, Modifiers, PointerButton};

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let bin = std::env::current_exe().unwrap();
        let desk = root.join("alpha.desktop");
        std::fs::write(&desk, desktop_entry_text("Alpha", &bin, "--one")).unwrap();

        let source = ProgramSource::Installed { catalog: root.clone(), entry: desk.clone() };
        let proof_v1 = match source.load_proof(&[]) {
            ProgramItemLoad::Loaded(p) => p,
            _ => panic!("expected proof"),
        };
        let mut entry = ProgramEntry {
            name: "Alpha".into(),
            row: ProgramRow::Item(source.clone()),
            proof: Some(proof_v1.clone()),
            gesture: None,
        };

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let s = 1.5_f32;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let scope = PickerWriteScope {
            owner: 7,
            login: (3, 4),
            visit: 11,
            epoch: 12,
            viewport: ctx.viewport_id(),
        };

        // 1. Verify 150% layout geometry: toolbar buttons (including Refresh), path breadcrumb,
        //    Incomplete status banner, and rows fit inside the right pane without overlap.
        let mut row_rect = Rect::NOTHING;
        let mut pane_clip = view;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
            let pane = zoo::paint_paged_subpage_chrome(
                ui.painter(),
                view,
                t!("Choose…"),
                &[(t!("Installed"), false, false), (t!("Files"), true, false)],
                s,
            );
            pane_clip = pane.intersect(view);
            let mut y = 16.0 * s;
            zoo::paint_zoo_section_heading(ui.painter(), pane.left(), &mut y, pane.width(), t!("Choose…"), true, s);
            let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
            let btn_step = btn_h + 10.0 * s;
            let mut left = pane.left();
            let mut btn_rects = Vec::new();
            for (icon, label) in [
                (icons::FOLDER, t!("Installed")),
                (icons::FOLDER, t!("Files")),
                (icons::REFRESH, t!("Refresh")),
                (icons::BACK, t!("Parent folder")),
                (icons::BACK, t!("Back")),
            ] {
                let est_w = program_browser_control_width(ui.painter(), icon, label, pane.width(), s);
                if left > pane.left() && left + est_w > pane.right() {
                    left = pane.left();
                    y += btn_step;
                }
                let r = Rect::from_min_size(pos2(left, y), vec2(est_w, btn_h));
                assert!(r.right() <= pane.right() + 0.5);
                assert!(r.height() >= paint::MIN_HIT_TARGET_PX);
                for prev in &btn_rects {
                    assert!(!r.intersects(*prev), "toolbar overlap at 150%");
                }
                btn_rects.push(r);
                left = r.right() + 12.0 * s;
            }
            let toolbar_bottom = y + btn_h;
            y += btn_h + 18.0 * s;
            assert!(y >= toolbar_bottom);

            let path_bar = Rect::from_min_size(pos2(pane.left(), y), vec2(pane.width(), 34.0 * s));
            let inner = path_bar.shrink2(vec2(zoo::CARD_PAD_CSS * s, 0.0));
            let galley = cover_breadcrumb_galley(ui.painter(), &root.join("LongSubfolder").join("Games"), inner.width(), s);
            assert!(galley.size().x <= inner.width() + 1.0);
            y = path_bar.bottom() + 10.0 * s;

            let banner = paint_program_browser_status_banner(
                ui.painter(), pane.left(), &mut y, pane.width(), s, true, SpPalette::GREYNEUTRAL_11,
                icons::WARNING, t!("Incomplete"),
            );
            assert!(banner.top() >= path_bar.bottom());
            assert!(y >= banner.bottom());

            let row_h = (56.0 * s).max(paint::MIN_HIT_TARGET_PX);
            row_rect = Rect::from_min_size(pos2(pane.left(), y), vec2(pane.width(), row_h));
            assert!(row_rect.top() >= banner.bottom());
            assert!(pane_clip.contains_rect(row_rect));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        // 2. Multi-frame held-A & late-scan/revision-change guard using production program_browser_row_press.
        let mut bp = BigPicture::default();
        let instance = 42;
        let rev1 = 1;
        let id_rev1 = program_entry_id(instance, rev1, &entry.row);
        bp.focus.current = Some(id_rev1);

        // Frame 1 (first appearance): held A (recording_fresh_a=false) -> rejected.
        // Even fresh A on first appearance (no prior settled frame) -> rejected.
        for (press, fresh_a, rev, scanning, expect_open) in [
            (true, false, rev1, false, false), // frame 1: held A on first frame
            (true, false, rev1, false, false), // frame 2: still held A (not fresh)
            (true, true,  rev1, true,  false), // frame 3: fresh A while refreshing -> blocked!
            (false, false, rev1, false, false), // frame 4: settled idle frame establishes witness
            (true, true,  rev1 + 1, false, false), // frame 5: late/new revision arrived -> witness invalid!
            (false, false, rev1 + 1, false, false), // frame 6: settled idle on rev2 establishes witness
            (true, true,  rev1 + 1, false, true),  // frame 7: fresh A on settled rev2 -> accepted!
        ] {
            let id = program_entry_id(instance, rev, &entry.row);
            bp.focus.current = Some(id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                bp.recording_fresh_a = fresh_a;
                bp.focus.begin(ui, None, press);
                let before = bp.focus.controller_press_on(id);
                let hit = zoo::zoo_action_row(
                    ui, &mut bp.focus, id, row_rect, pane_clip, Some(icons::FOLDER),
                    "Alpha", t!("Select"), false, false, s,
                );
                let picked = program_browser_row_press(
                    &mut bp, ui, &mut entry, instance, rev, id, row_rect, pane_clip,
                    &hit, before, Some(scope), true, !scanning,
                );
                assert_eq!(picked.is_some(), expect_open);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }

        // 3. Pointer down on rev2, then scan changes revision to rev3 before pointer release -> rejected!
        let rev2 = rev1 + 1;
        let rev3 = rev1 + 2;
        let at = row_rect.center();
        let down_ev = Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
        let up_ev = Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE };
        for (step, (rev, events, expect_open)) in [
            (rev2, vec![], false),        // visible before down
            (rev2, vec![down_ev], false), // pointer down on rev2
            (rev3, vec![up_ev], false),   // revision changed before release -> must NOT open!
        ].into_iter().enumerate() {
            let id = program_entry_id(instance, rev, &entry.row);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, events, ..Default::default() }, |ui| {
                bp.recording_fresh_a = false;
                bp.focus.begin(ui, None, false);
                let before = bp.focus.controller_press_on(id);
                let hit = zoo::zoo_action_row(
                    ui, &mut bp.focus, id, row_rect, pane_clip, Some(icons::FOLDER),
                    "Alpha", t!("Select"), false, false, s,
                );
                let picked = program_browser_row_press(
                    &mut bp, ui, &mut entry, instance, rev, id, row_rect, pane_clip,
                    &hit, before, Some(scope), true, true,
                );
                assert_eq!(picked.is_some(), expect_open);
                if step == 1 {
                    assert!(entry.gesture.as_ref().and_then(|g| g.down).is_some());
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn m29c_async_driver_polls_bounded_snapshot_and_cancels_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let bin = std::env::current_exe().unwrap();
        let cat = root.join("async-apps");
        std::fs::create_dir(&cat).unwrap();
        std::fs::write(cat.join("one.desktop"), desktop_entry_text("Async Game", &bin, "--ok")).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut browser = ProgramBrowser::new_with_driver(
            true,
            Some(vec![cat]),
            vec![root],
            ProgramScanLimits::default(),
            ProgramScanDriver::Async(rt.handle().clone(), ctx),
        );
        assert_eq!(browser.refresh(program_mode_id(true)), None);
        assert!(browser.is_scanning());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let outcome = loop {
            if let Some(outcome) = browser.poll_scan() {
                break outcome;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for async catalog scan");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(outcome, ProgramFocusOutcome::Fallback(program_mode_id(true)));
        assert!(!browser.is_scanning());
        assert_eq!(browser.status(), Some(ProgramSnapshotStatus::Ready));
        assert_eq!(browser.entries().len(), 1);
        assert_eq!(browser.entries()[0].name, "Async Game");

        // Dropping a browser with an active pending scan flips its cancel flag immediately.
        let mut dropping = ProgramBrowser::new_with_driver(
            false,
            None,
            vec![],
            ProgramScanLimits::default(),
            ProgramScanDriver::Manual,
        );
        assert_eq!(dropping.refresh(program_refresh_id()), None);
        let cancel = std::sync::Arc::clone(&dropping.pending.as_ref().unwrap().cancel);
        assert!(!cancel.load(Ordering::Acquire));
        drop(dropping);
        assert!(cancel.load(Ordering::Acquire));
    }
}

fn strip_outer_quotes(raw: &str) -> &str {
    let mut s = raw.trim();
    while let Some(inner) = s.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        let trimmed = inner.trim();
        if trimmed.contains('"') && !(trimmed.starts_with('"') && trimmed.ends_with('"')) {
            break;
        }
        s = trimmed;
    }
    s
}

fn is_env_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Shell-style word split matching `client::launch::shell_words`: single and
/// double quotes preserve spaces, Chinese characters, and nested opposite quotes.
fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut word = false;
    let mut quote = None;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word = true;
            }
            (None, c) if c.is_whitespace() => {
                if word {
                    out.push(std::mem::take(&mut cur));
                    word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                word = true;
            }
        }
    }
    if word {
        out.push(cur);
    }
    out
}

fn parse_launch_options(s: &str) -> (Vec<(String, String)>, Vec<String>, Vec<String>) {
    let words = shell_words(s);
    let Some(at) = words.iter().position(|w| w.eq_ignore_ascii_case("%command%")) else {
        return (Vec::new(), Vec::new(), words);
    };
    let mut before = words[..at].iter().peekable();
    let mut env = Vec::new();
    while let Some((name, value)) = before.peek().and_then(|w| w.split_once('=')).filter(|(n, _)| is_env_name(n)) {
        env.push((name.to_string(), value.to_string()));
        before.next();
    }
    let wrapper = before.cloned().collect();
    let args = words[at + 1..].iter().filter(|w| !w.eq_ignore_ascii_case("%command%")).cloned().collect();
    (env, wrapper, args)
}

fn resolve_working_dir(exe: &Path, start_dir: &str) -> Option<PathBuf> {
    if start_dir.contains('\0') {
        return None;
    }
    let start = strip_outer_quotes(start_dir);
    let fallback = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    Some(if start.is_empty() { fallback } else { fallback.join(start) })
}

fn normalize_artwork_path(icon: &str) -> Option<Option<PathBuf>> {
    if icon.contains('\0') {
        return None;
    }
    let cleaned = strip_outer_quotes(icon);
    Some((!cleaned.is_empty()).then(|| PathBuf::from(cleaned)))
}

/// Normalized, read-only launch specification derived from a Non-Steam
/// shortcut without mutating Steam's `shortcuts.vdf`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchSpec {
    exe: PathBuf,
    working_dir: PathBuf,
    env: Vec<(String, String)>,
    wrapper: Vec<String>,
    args: Vec<String>,
    artwork: Option<PathBuf>,
}

impl LaunchSpec {
    fn from_shortcut(shortcut: &Shortcut) -> Option<Self> {
        if shortcut.exe.contains('\0') || shortcut.launch_options.contains('\0') {
            return None;
        }
        let exe_str = strip_outer_quotes(&shortcut.exe);
        if exe_str.is_empty() {
            return None;
        }
        let exe = PathBuf::from(exe_str);
        let working_dir = resolve_working_dir(&exe, &shortcut.start_dir)?;
        let (env, wrapper, args) = parse_launch_options(&shortcut.launch_options);
        let artwork = normalize_artwork_path(&shortcut.icon)?;
        Some(Self { exe, working_dir, env, wrapper, args, artwork })
    }

    fn same_launch(&self, other: &Self) -> bool {
        self.exe == other.exe
            && self.working_dir == other.working_dir
            && self.env == other.env
            && self.wrapper == other.wrapper
            && self.args == other.args
    }

    fn artwork_valid(&self) -> bool {
        self.artwork.as_ref().is_none_or(|p| !p.as_os_str().is_empty())
    }
}

fn same_display_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Opaque in-process identity for the exact discovery payload; no path,
/// arguments, display position or label is passed through a Library action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ImportSourceKey(Id);

impl ImportSourceKey {
    /// Sort-only opaque source identity. Never display the value or its
    /// underlying fields as a disambiguation label.
    pub(super) fn label_order(self) -> u64 { self.0.value() }

    fn of(shortcut: &Shortcut) -> Self {
        // The same fields as Shortcut::same_import; icon changes do not
        // change the underlying choice.
        Self(Id::new(("steam-import-source", shortcut.app_id, &shortcut.name,
            &shortcut.exe, &shortcut.start_dir, &shortcut.launch_options, shortcut.hidden)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DiscoveredImport {
    pub key: ImportSourceKey,
    pub name: String,
}

pub(super) fn discover_library_imports(input: Vec<(Shortcut, bool)>) -> Vec<DiscoveredImport> {
    use std::collections::{HashMap, HashSet, VecDeque};

    // Keep the existing discovery projection (hidden/imported excluded, first
    // nonzero AppID only). Recover its exact VDF occurrence before any UI sort
    // or filter; names are never sufficient for opening or returning to a row.
    let mut keys: HashMap<_, VecDeque<_>> = HashMap::new();
    for (shortcut, new) in &input {
        if *new && !shortcut.hidden && !shortcut.name.trim().is_empty() {
            keys.entry((shortcut.app_id, shortcut.display_name())).or_default()
                .push_back(ImportSourceKey::of(shortcut));
        }
    }
    let mut seen = HashSet::new();
    crate::builtin::library::bp_discovered_shortcuts(input).into_iter().filter_map(|(id, name)| {
        let key = keys.get_mut(&(id, name.clone()))?.pop_front()?;
        seen.insert(key).then_some(DiscoveredImport { key, name })
    }).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportOrigin {
    Toolbar,
    Card(ImportSourceKey),
}

impl ImportOrigin {
    pub(super) fn opener(self, owner: u64) -> Id {
        match self {
            Self::Toolbar => steam_import_id(),
            Self::Card(key) => Id::unique(("bp-lib-vdf-source", owner, key)),
        }
    }

    pub(super) fn is_on_library(self, owner: u64,
        items: &[super::steam_ui::library::LibraryShortcutItem],
    ) -> bool {
        match self {
            Self::Toolbar => true,
            Self::Card(key) => items.iter().filter(|item| {
                item.owner == owner && item.needs_import && item.import_source == Some(key)
                    && item.focus_id == self.opener(owner)
            }).count() == 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LibraryImportScope {
    pub parent: super::steam_ui::library::FilterScope,
    pub login: u64,
    pub viewport: egui::ViewportId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LibraryImportTicket {
    pub scope: LibraryImportScope,
    pub revision: u64,
    pub source: ImportOrigin,
}

impl LibraryImportTicket {
    pub(super) fn is_current(self, scope: Option<LibraryImportScope>, revision: u64,
        items: &[super::steam_ui::library::LibraryShortcutItem],
    ) -> bool {
        scope == Some(self.scope) && revision == self.revision
            && self.source.is_on_library(self.scope.parent.owner, items)
    }
}

struct LibraryImportParent {
    ctx: egui::Context,
    ticket: LibraryImportTicket,
    scroll: super::focus::Scroller,
}

#[derive(Clone, Copy)]
enum LibraryShortcutReturnOrigin {
    Import(ImportOrigin),
    Program { created: Option<Id>, session: (u64, u64) },
}

#[derive(Clone)]
pub(super) struct LibraryImportReturn {
    scope: LibraryImportScope,
    origin: LibraryShortcutReturnOrigin,
    pub query: String,
    pub scroll: super::focus::Scroller,
}

impl LibraryImportReturn {
    fn belongs_to(&self, scope: Option<LibraryImportScope>, session: (u64, u64)) -> bool {
        scope == Some(self.scope) && match self.origin {
            LibraryShortcutReturnOrigin::Import(_) => true,
            LibraryShortcutReturnOrigin::Program { session: saved, .. } => saved == session,
        }
    }

    pub(super) fn opener(&self, items: &[super::steam_ui::library::LibraryShortcutItem]) -> Id {
        let owner = self.scope.parent.owner;
        match self.origin {
            LibraryShortcutReturnOrigin::Import(origin) => {
                if origin.is_on_library(owner, items) { origin.opener(owner) } else { steam_import_id() }
            }
            LibraryShortcutReturnOrigin::Program { created, .. } => created.filter(|&key| {
                items.iter().filter(|item| item.focus_id == key).count() == 1
                    && items.iter().any(|item| item.owner == owner && !item.needs_import && item.focus_id == key)
            }).unwrap_or_else(add_program_id),
        }
    }
}

fn library_return_slot(ctx: &egui::Context) -> Id {
    Id::new(("bp-steam-import-return", ctx.viewport_id()))
}

fn library_transition_slot(ctx: &egui::Context) -> Id {
    Id::new(("bp-steam-import-return-frame", ctx.viewport_id()))
}

pub(super) fn library_import_transition(ctx: &egui::Context) -> bool {
    let slot = library_transition_slot(ctx);
    ctx.data(|d| d.get_temp::<u64>(slot)) == Some(ctx.cumulative_frame_nr())
}

pub(super) fn take_library_import_return(bp: &BigPicture, ui: &Ui, f: &Frame, interactive: bool)
    -> Option<LibraryImportReturn>
{
    let ctx = ui.ctx();
    let current = super::screens::library_import_scope(bp, ui, f);
    let slot = library_return_slot(ctx);
    let guarded = library_transition_slot(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        let saved = d.get_temp::<LibraryImportReturn>(slot)?;
        if !saved.belongs_to(current, picker_session(f)) {
            d.remove::<LibraryImportReturn>(slot);
            return None;
        }
        if !interactive { return None; }
        d.remove::<LibraryImportReturn>(slot);
        d.insert_temp(guarded, frame);
        Some(saved)
    })
}

struct Candidate {
    shortcut: Shortcut,
    name: String,
    label: String,
    added: bool,
    selected: bool,
}

pub(super) struct Picker {
    owner: u64,
    entries: Vec<Candidate>,
    previous_query: String,
    revision: u64,
    reveal: Option<usize>,
    library_parent: Option<LibraryImportParent>,
    library_opening: Option<ImportOrigin>,
    library_opening_frame: Option<u64>,
    cover_browser: Option<CoverBrowser>,
    create_program: Option<CreateProgram>,
    // UI-only witness; a new Picker never inherits an old contact or selection.
    write_session: Option<(u64, u64)>,
    import_gesture: Option<PickerGesture<ImportSelection>>,
    y_selection: Option<(u64, PickerWriteScope, ImportSelection)>,
}

#[derive(Clone, Copy)]
struct CreateProgramParent {
    scope: LibraryImportScope,
    scroll: super::focus::Scroller,
}

#[derive(Default)]
struct CreateProgram {
    chosen: Option<(ProgramSource, DesktopProgram)>,
    chosen_witness: Option<ProgramItemProof>,
    browser: Option<ProgramBrowser>,
    ctx: egui::Context,
    parent: Option<CreateProgramParent>,
    last_back_frame: Option<u64>,
}
impl CreateProgram {
    fn focus_id(&self) -> Id { if self.chosen.is_some() { create_add_id() } else { create_choose_id() } }
}

impl Picker {
    fn new(owner: u64, shortcuts: Vec<(Shortcut, bool)>, previous_query: String) -> Self {
        let mut entries: Vec<_> = shortcuts.into_iter().map(|(shortcut, new)| Candidate {
            name: shortcut.display_name(),
            label: String::new(),
            shortcut,
            added: !new,
            selected: false,
        }).collect();
        entries.sort_by_cached_key(|entry| (entry.added, entry.name.to_lowercase()));
        for group in entries.chunk_by_mut(|a, b| a.added == b.added && same_display_name(&a.name, &b.name)) {
            if group.len() > 1 {
                let ids: Vec<u32> = group.iter().map(|entry| entry.shortcut.app_id).collect();
                for (i, entry) in group.iter_mut().enumerate() {
                    // Source ID or local position, never the private command line.
                    let id = entry.shortcut.app_id;
                    let unique_id = id != 0 && ids.iter().filter(|&&other| other == id).count() == 1;
                    entry.label = if unique_id {
                        format!("ID {id} · {}", entry.name)
                    } else if id != 0 {
                        format!("#{} · ID {id} · {}", i + 1, entry.name)
                    } else {
                        format!("#{} · {}", i + 1, entry.name)
                    };
                }
            }
        }
        Self { owner, entries, previous_query, revision: 0, reveal: None, library_parent: None,
            library_opening: None, library_opening_frame: None, cover_browser: None, create_program: None,
            write_session: None, import_gesture: None, y_selection: None }
    }

    fn cover_browser(owner: u64, target_key: Id, target_name: String, previous_query: String) -> Self {
        Self {
            owner,
            entries: Vec::new(),
            previous_query,
            revision: 0,
            reveal: None,
            library_parent: None,
            library_opening: None,
            library_opening_frame: None,
            cover_browser: Some(CoverBrowser::new(target_key, target_name)),
            create_program: None,
            write_session: None,
            import_gesture: None,
            y_selection: None,
        }
    }

    fn unique_unimported(&self, key: ImportSourceKey) -> Option<usize> {
        let mut matches = self.entries.iter().enumerate().filter(|(_, e)| {
            !e.added && !e.shortcut.hidden && !e.shortcut.name.trim().is_empty()
                && ImportSourceKey::of(&e.shortcut) == key
        });
        let (index, _) = matches.next()?;
        matches.next().is_none().then_some(index)
    }

    fn selected(&self) -> impl Iterator<Item = &Shortcut> {
        self.entries.iter().filter(|e| e.selected && !e.added).map(|e| &e.shortcut)
    }

    // Recheck on explicit confirmation. An updater may change the
    // target, profile or visibility after the user has opened the picker.
    fn confirm(&self, owner: u64, fresh: &[(Shortcut, bool)]) -> Option<Vec<Shortcut>> {
        if owner == 0 || self.owner != owner {
            return None;
        }
        let mut used = vec![false; fresh.len()];
        let picks = self.selected().map(|pick| {
            let pick_spec = LaunchSpec::from_shortcut(pick)?;
            let index = fresh.iter().zip(&used).position(|((now, new), taken)| {
                !*taken
                    && *new
                    && pick.same_import(now)
                    && LaunchSpec::from_shortcut(now)
                        .is_some_and(|now_spec| pick_spec.same_launch(&now_spec) && now_spec.artwork_valid())
            })?;
            used[index] = true;
            Some(fresh[index].0.clone())
        }).collect::<Option<Vec<_>>>()?;
        (!picks.is_empty()).then_some(picks)
    }

    // Refresh never selects a new download. Carry explicit choices only
    // when the entire selection is still identical and available.
    fn refresh(&mut self, fresh: Vec<(Shortcut, bool)>, query: &Query) -> Option<&'static str> {
        let mut filtered = false;
        let mut next = Self::new(self.owner, fresh, std::mem::take(&mut self.previous_query));
        next.library_parent = self.library_parent.take();
        next.write_session = self.write_session;
        next.revision = self.revision.wrapping_add(1);
        let mut used = vec![false; self.entries.len()];
        for (index, entry) in next.entries.iter_mut().enumerate() {
            if entry.added {
                continue;
            }
            if let Some(old_index) = self.entries.iter().zip(&used).position(|(old, taken)| {
                !*taken && !old.added && old.shortcut.same_import(&entry.shortcut)
            }) {
                used[old_index] = true;
                // Artwork is not an import identity, but a malformed replacement
                // must invalidate consent now, not only on the next confirm.
                entry.selected = self.entries[old_index].selected
                    && LaunchSpec::from_shortcut(&entry.shortcut).is_some_and(|spec| spec.artwork_valid());
            } else if !entry.matches(query) {
                filtered = true;
            } else if next.reveal.is_none() {
                next.reveal = Some(index);
            }
        }
        let reset = self.selected().count() != next.selected().count();
        if reset {
            for entry in &mut next.entries {
                entry.selected = false;
            }
        }
        *self = next;
        if reset {
            Some(t!("The shortcut list changed. Review it and select again."))
        } else if filtered && self.reveal.is_none() {
            Some(t!("Clear the filter to see newly available shortcuts."))
        } else {
            None
        }
    }

    fn review_again(&mut self, fresh: Vec<(Shortcut, bool)>, query: &Query) {
        let _ = self.refresh(fresh, query);
        for entry in &mut self.entries {
            entry.selected = false;
        }
    }

    fn select_visible(&mut self, query: &Query, selected: bool) {
        for entry in &mut self.entries {
            if !entry.added && entry.matches(query) {
                entry.selected = selected;
            }
        }
    }
}

#[cfg(test)]
mod w20_shortcut_import_tests {
    use super::*;
    use super::super::steam_ui::library::{FilterScope, LibraryShortcutItem};

    fn shortcut(app_id: u32, executable: &str) -> Shortcut {
        Shortcut { app_id, name: "Same Title".into(), exe: executable.into(), ..Shortcut::default() }
    }

    fn scope() -> LibraryImportScope {
        LibraryImportScope {
            parent: FilterScope { owner: 7, visit: 12, epoch: 14 },
            login: 9,
            viewport: egui::ViewportId::ROOT,
        }
    }

    fn card(owner: u64, key: ImportSourceKey) -> LibraryShortcutItem {
        LibraryShortcutItem {
            owner,
            needs_import: true,
            import_source: Some(key),
            index: 0,
            focus_id: ImportOrigin::Card(key).opener(owner),
            name: "Same Title".into(), sort_name: "Same Title".into(),
            cover_path: None,
            has_custom_cover: false,
            stop: None,
            history: None,
        }
    }

    #[test]
    fn w20_shortcut_import_picks_exact_unselected_same_name_after_sort() {
        let z = shortcut(4, "/synthetic/z");
        let mut a = shortcut(4, "/synthetic/a");
        a.start_dir = "/synthetic/first".into();
        let source = ImportSourceKey::of(&a);
        let early = Shortcut { name: "Alpha".into(), ..shortcut(8, "/synthetic/early") };
        for rows in [vec![(z.clone(), true), (a.clone(), true), (early.clone(), true)],
            vec![(early.clone(), true), (a.clone(), true), (z.clone(), true)]]
        {
            let picker = Picker::new(7, rows, String::new());
            let index = picker.unique_unimported(source).expect("exact source");
            assert_eq!(index, 1 + usize::from(picker.entries[1].shortcut.exe != a.exe));
            assert!(picker.entries[index].shortcut.same_import(&a));
            assert_eq!(picker.selected().count(), 0);
        }
    }

    #[test]
    fn w20_shortcut_import_replacement_removal_duplicates_and_imported_fail_closed() {
        let a = shortcut(4, "/synthetic/same");
        let mut replaced = a.clone();
        replaced.launch_options = "--different".into();
        let key = ImportSourceKey::of(&a);
        for rows in [vec![], vec![(replaced, true)], vec![(a.clone(), false)],
            vec![(a.clone(), true), (a.clone(), true)]]
        {
            let picker = Picker::new(7, rows, String::new());
            assert_eq!(picker.unique_unimported(key), None);
            assert_eq!(picker.selected().count(), 0);
        }
        let mut icon_refresh = a.clone();
        icon_refresh.icon = "/synthetic/new.png".into();
        assert_eq!(Picker::new(7, vec![(icon_refresh, true)], String::new()).unique_unimported(key), Some(0));
    }

    #[test]
    fn w20_shortcut_import_parent_reveals_same_card_or_exact_toolbar() {
        let source = ImportSourceKey::of(&shortcut(4, "/synthetic/expected"));
        let other = ImportSourceKey::of(&shortcut(4, "/synthetic/other"));
        let scope = scope();
        let ticket = LibraryImportTicket { scope, revision: 19, source: ImportOrigin::Card(source) };
        let mut scroll = super::super::focus::Scroller::default();
        scroll.pos = 670.0;
        scroll.target = 704.0;
        let mut saved = LibraryImportReturn { scope, origin: LibraryShortcutReturnOrigin::Import(ticket.source),
            query: "old query".into(), scroll };
        assert_eq!(saved.opener(&[card(7, other), card(7, source)]), ticket.source.opener(7));
        assert_eq!(saved.opener(&[card(7, source), card(7, other)]), ticket.source.opener(7));
        assert_eq!(saved.opener(&[card(7, other), card(8, source)]), steam_import_id());
        assert_eq!(saved.opener(&[card(7, source), card(7, source)]), steam_import_id());
        assert_eq!((saved.scroll.pos, saved.scroll.target, saved.query.as_str()), (670.0, 704.0, "old query"));
        saved.origin = LibraryShortcutReturnOrigin::Import(ImportOrigin::Toolbar);
        assert_eq!(saved.opener(&[card(7, source)]), steam_import_id());
    }

    #[test]
    fn w38_program_return_resolves_exact_reordered_same_name_and_artwork() {
        let scope = scope();
        let key = Id::new("created");
        let session = (11, scope.login);
        let saved = LibraryImportReturn {
            scope, origin: LibraryShortcutReturnOrigin::Program { created: Some(key), session },
            query: "kept".into(), scroll: Default::default(),
        };
        let a = ImportSourceKey::of(&shortcut(4, "/synthetic/甲 test"));
        let b = ImportSourceKey::of(&shortcut(4, "/synthetic/乙 test"));
        let near = LibraryShortcutItem {
            focus_id: Id::new("sibling"), needs_import: false, import_source: None,
            has_custom_cover: true, cover_path: Some("synthetic-shared-image".into()), ..card(7, a)
        };
        let created = LibraryShortcutItem { focus_id: key, ..near.clone() };
        assert_eq!(saved.opener(&[near.clone(), created.clone()]), key);
        assert_eq!(saved.opener(&[created.clone(), near.clone()]), key);
        assert_eq!(saved.opener(&[near.clone()]), add_program_id());
        assert_eq!(saved.opener(&[near, LibraryShortcutItem { owner: 8, ..created.clone() }]), add_program_id());
        assert_eq!(saved.opener(&[created.clone(), created]), add_program_id());
        assert_eq!(saved.opener(&[LibraryShortcutItem { focus_id: key, ..card(7, b) }]), add_program_id());
        assert!(saved.belongs_to(Some(scope), session));
        assert!(!saved.belongs_to(Some(scope), (12, scope.login)));
        assert!(!saved.belongs_to(Some(LibraryImportScope {
            parent: FilterScope { epoch: 15, ..scope.parent }, ..scope
        }), session));
        assert!(!saved.belongs_to(None, session));
    }

    #[test]
    fn w50_m4_program_return_context_lock_preserves_exact_visit() {
        let ctx = egui::Context::default();
        let other = egui::Context::default();
        let slot = library_return_slot(&ctx);
        let other_slot = library_return_slot(&other);
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.tab = Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::NonSteam;
        bp.page_since = 5.0;
        bp.page_focus_epoch = 14;
        let mut scope = scope();
        scope.parent.visit = bp.page_since.to_bits();
        scope.viewport = ctx.viewport_id();
        let session = (11, scope.login);
        let created = Id::new("w50-created-program");
        let make_picker = || {
            let mut picker = Picker::new(scope.parent.owner, vec![], "old query".into());
            picker.write_session = Some(session);
            let mut scroll = super::super::focus::Scroller::default();
            scroll.pos = 670.0;
            scroll.target = 704.0;
            picker.create_program = Some(CreateProgram {
                ctx: ctx.clone(),
                parent: Some(CreateProgramParent { scope, scroll }),
                ..Default::default()
            });
            picker
        };
        // Invoke the actual completion path, not a separate model of its stamp.
        finish_create_program(&mut bp, make_picker(), Some(created));
        let saved = ctx.data(|d| d.get_temp::<LibraryImportReturn>(slot)).unwrap();
        assert!(saved.belongs_to(Some(scope), session));
        assert!(matches!(saved.origin, LibraryShortcutReturnOrigin::Program {
            created: Some(key), session: actual
        } if key == created && actual == session));
        assert_eq!((saved.query.as_str(), saved.scroll.pos, saved.scroll.target),
            ("old query", 670.0, 704.0));
        assert!(other.data(|d| d.get_temp::<LibraryImportReturn>(other_slot)).is_none());
        ctx.data_mut(|d| d.remove::<LibraryImportReturn>(slot));
        finish_create_program(&mut bp, make_picker(), None);
        let cancelled = ctx.data(|d| d.get_temp::<LibraryImportReturn>(slot)).unwrap();
        assert!(matches!(cancelled.origin,
            LibraryShortcutReturnOrigin::Program { created: None, session: actual } if actual == session));
        ctx.data_mut(|d| d.remove::<LibraryImportReturn>(slot));
        bp.page_focus_epoch += 1;
        finish_create_program(&mut bp, make_picker(), Some(created));
        assert!(ctx.data(|d| d.get_temp::<LibraryImportReturn>(slot)).is_none());
    }

    #[test]
    fn w20_shortcut_import_action_and_return_reject_other_login_visit_and_revision() {
        let scope = scope();
        let key = ImportSourceKey::of(&shortcut(4, "/synthetic/expected"));
        let ticket = LibraryImportTicket { scope, revision: 19, source: ImportOrigin::Card(key) };
        let items = [card(7, key)];
        let saved = LibraryImportReturn { scope, origin: LibraryShortcutReturnOrigin::Import(ticket.source),
            query: String::new(), scroll: Default::default() };
        assert!(ticket.is_current(Some(scope), 19, &items));
        assert!(!ticket.is_current(Some(scope), 20, &items));
        assert!(!ticket.is_current(Some(scope), 19, &[card(8, key)]));
        assert!(saved.belongs_to(Some(scope), (11, 9)));
        for stale in [
            LibraryImportScope { login: 10, ..scope },
            LibraryImportScope { parent: FilterScope { owner: 8, ..scope.parent }, ..scope },
            LibraryImportScope { parent: FilterScope { visit: 13, ..scope.parent }, ..scope },
            LibraryImportScope { parent: FilterScope { epoch: 15, ..scope.parent }, ..scope },
            LibraryImportScope { viewport: egui::ViewportId::from_hash_of("secondary"), ..scope },
        ] {
            assert!(!ticket.is_current(Some(stale), 19, &items));
            assert!(!saved.belongs_to(Some(stale), (11, 9)));
        }
        assert!(!saved.belongs_to(None, (11, 9)));
    }
}

impl Candidate {
    fn matches(&self, query: &Query) -> bool {
        query.matches_any(&[&self.name, &self.label])
    }
}

#[derive(Clone, Copy)]
struct Imported {
    owner: u64,
    frame: u64,
    key: Id,
}

impl Imported {
    fn belongs_to(self, owner: u64, frame: u64) -> bool {
        owner != 0 && self.owner == owner && frame.checked_sub(self.frame).is_some_and(|age| age <= 1)
    }

    fn target(self, owner: u64, frame: u64, rows: &[crate::builtin::library::ShortcutRow]) -> Option<Id> {
        (self.belongs_to(owner, frame) && rows.iter().any(|row| row.key == self.key)).then_some(self.key)
    }
}

fn result_id() -> Id {
    Id::unique("bp-new-shortcut")
}

pub(super) fn import_id() -> Id {
    Id::unique("bp-shortcut-import")
}

pub(super) fn steam_import_id() -> Id {
    Id::unique("bp-steam-lib-import-shortcuts")
}

// A displayed identity and the Library extension may process a switch in
// different frames. Require both to agree with the owner captured by the action.
fn active_shortcut_count(
    lib: &crate::builtin::library::Library,
    state: &client::State,
    owner: u64,
) -> Option<usize> {
    if super::identity::viewer(state) != Some(owner) {
        return None;
    }
    lib.bp_shortcut_count_for(owner)
}

pub(super) fn open_picker(bp: &mut BigPicture, f: &mut Frame) {
    let Some(owner) = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo) else {
        f.actions.push(Action::Toast(t!("Sign in to import your Steam shortcuts.").into()));
        return;
    };
    let Some(shortcuts) = with_library(f.app, f.actions, |lib, ctx|
        active_shortcut_count(lib, ctx.state, owner).map(|_| lib.steam_shortcuts(ctx))).flatten() else { return };
    let mut picker = Picker::new(owner, shortcuts, std::mem::take(&mut bp.library_query));
    picker.write_session = Some(picker_session(f));
    bp.shortcut_picker = Some(picker);
    bp.library_search_open = false;
    bp.focus.current = None;
    *bp.scroller("page") = Default::default();
}

// Steam Game Mode carries a scoped originating widget. The legacy library
// still uses open_picker and its existing toolbar/drop-down behavior.
pub(super) fn open_library_picker(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, ticket: LibraryImportTicket) -> bool {
    if super::screens::library_import_scope(bp, ui, f) != Some(ticket.scope)
        || bp.shortcut_picker.is_some() || !accepts_input(bp, ui) || bp.library_search_open
    {
        return false;
    }
    let owner = ticket.scope.parent.owner;
    let Some(shortcuts) = with_library(f.app, f.actions, |lib, ctx| {
        active_shortcut_count(lib, ctx.state, owner).map(|_| lib.steam_shortcuts(ctx))
    }).flatten() else { return false };
    let mut picker = Picker::new(owner, shortcuts, String::new());
    // A cached card may disappear or be replaced without the list count
    // changing. Resolve its exact payload against the live picker, or abort.
    if let ImportOrigin::Card(key) = ticket.source && picker.unique_unimported(key).is_none() {
        return false;
    }
    picker.previous_query = std::mem::take(&mut bp.library_query);
    picker.library_parent = Some(LibraryImportParent {
        ticket,
        ctx: ui.ctx().clone(),
        scroll: *bp.scroller("page"),
    });
    picker.library_opening = Some(ticket.source);
    picker.write_session = Some(picker_session(f));
    bp.shortcut_picker = Some(picker);
    bp.library_search_open = false;
    bp.focus.pause_frame();
    bp.focus.current = None;
    *bp.scroller("page") = Default::default();
    true
}

pub(super) fn add_program_id() -> Id { Id::unique("bp-steam-library-add-program") }

pub(super) fn open_create_program(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) {
    if !detail_input_allowed(bp, ui, f) || bp.shortcut_picker.is_some() { return; }
    let Some(owner) = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo) else {
        f.actions.push(Action::Toast(t!("Sign in to import your Steam shortcuts.").into()));
        return;
    };
    let Some(scope) = super::screens::library_import_scope(bp, ui, f).filter(|s| s.parent.owner == owner)
    else { return };
    if with_library(f.app, f.actions, |lib, ctx| active_shortcut_count(lib, ctx.state, owner)).flatten().is_none() { return; }
    let mut picker = Picker::new(owner, Vec::new(), std::mem::take(&mut bp.library_query));
    picker.write_session = Some(picker_session(f));
    picker.create_program = Some(CreateProgram {
        ctx: ui.ctx().clone(), parent: Some(CreateProgramParent { scope, scroll: *bp.scroller("page") }),
        ..Default::default()
    });
    bp.shortcut_picker = Some(picker);
    program_focus(bp, create_choose_id());
    ui.ctx().request_repaint();
}

fn create_choose_id() -> Id { Id::unique("bp-program-choose") }
fn create_add_id() -> Id { Id::unique("bp-program-save") }
fn program_mode_id(installed: bool) -> Id { Id::unique(("bp-program-mode", installed)) }
fn program_refresh_id() -> Id { Id::unique("bp-program-refresh") }

fn program_focus(bp: &mut BigPicture, id: Id) {
    bp.focus.current = Some(id);
    bp.preferred = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.focus.pause_frame();
    *bp.scroller("page") = Default::default();
}

enum ProgramBrowserPick {
    Mode(bool),
    Refresh,
    Up,
    Close,
    Folder(PathBuf),
    Item(ProgramSource, ProgramItemProof),
}

fn program_browser_control_width(
    painter: &egui::Painter,
    icon: &str,
    label: &str,
    width: f32,
    s: f32,
) -> f32 {
    let text = format!("{icon}  {label}");
    (paint::text_width(painter, &text, ui::widgets::font(16.0 * s)) + zoo::BUTTON_PAD_X_CSS * 2.0 * s)
        .max(zoo::BUTTON_MIN_WIDTH_CSS * s)
        .min(width)
}

#[allow(clippy::too_many_arguments)]
fn paint_program_browser_status_banner(
    painter: &egui::Painter,
    x: f32,
    y: &mut f32,
    width: f32,
    s: f32,
    steam_skin: bool,
    text_dim: egui::Color32,
    icon: &str,
    label: &str,
) -> Rect {
    let banner_h = (36.0 * s).max(28.0);
    let banner_rect = Rect::from_min_size(pos2(x, *y), vec2(width, banner_h));
    let text = format!("{icon}  {label}");
    if steam_skin {
        zoo::paint_field_card(painter, banner_rect, false, s);
        zoo::paint_zoo_line(
            painter,
            pos2(banner_rect.left() + zoo::CARD_PAD_CSS * s, banner_rect.center().y),
            egui::Align2::LEFT_CENTER,
            &text,
            zoo::ZooTypeStyle::BodySmall,
            (banner_rect.width() - zoo::CARD_PAD_CSS * 2.0 * s).max(1.0),
            s,
        );
    } else {
        paint::line(
            painter,
            pos2(x, banner_rect.center().y),
            egui::Align2::LEFT_CENTER,
            &text,
            ui::widgets::font_medium(18.0 * s),
            text_dim,
            width,
        );
    }
    *y = banner_rect.bottom() + 10.0 * s;
    banner_rect
}

#[allow(clippy::too_many_arguments)]
fn program_row_hit(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    name: &str,
    status: &str,
) -> super::focus::Hit {
    if !ui.clip_rect().intersects(rect) {
        let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
        if f.is_steam_skin() && hit.focused {
            bp.focus.hide_ring();
        }
        return hit;
    }
    if f.is_steam_skin() {
        zoo::zoo_action_row(ui, &mut bp.focus, id, rect, ui.clip_rect(), Some(icon), name, status, false, false, f.s)
    } else {
        compact_row(bp, ui, f, id, rect, icon, name, status)
    }
}

#[allow(clippy::too_many_arguments)]
fn program_browser_row_press(
    bp: &mut BigPicture,
    ui: &Ui,
    entry: &mut ProgramEntry,
    snap_instance: u64,
    snap_revision: u64,
    id: Id,
    hit_rect: Rect,
    clip: Rect,
    hit: &super::focus::Hit,
    before: bool,
    scope: Option<PickerWriteScope>,
    settled: bool,
    can_activate: bool,
) -> Option<ProgramBrowserPick> {
    let candidate = if can_activate {
        scope
            .filter(|_| super::recording_full_rect(hit_rect, clip))
            .map(|scope| {
                (
                    scope,
                    ProgramRowGestureTarget {
                        instance: snap_instance,
                        revision: snap_revision,
                        row: entry.row.clone(),
                        proof: entry.proof.clone(),
                    },
                )
            })
    } else {
        None
    };
    let selected = picker_visible_press(
        bp,
        ui,
        &mut entry.gesture,
        candidate,
        hit_rect,
        clip,
        hit,
        before,
        settled,
    );
    if selected {
        match (&entry.row, &entry.proof) {
            (ProgramRow::Folder(path), _) => Some(ProgramBrowserPick::Folder(path.clone())),
            (ProgramRow::Item(source), Some(proof)) => {
                Some(ProgramBrowserPick::Item(source.clone(), proof.clone()))
            }
            (ProgramRow::Item(_), None) => None,
        }
    } else {
        if can_activate
            && scope.is_some()
            && before
            && bp.recording_fresh_a
            && hit.activated
            && !ui.input(picker_pointer_busy)
        {
            reveal_picker_control(bp, ui, id, hit_rect, clip);
        }
        None
    }
}

fn apply_program_browser_scan_outcome(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    outcome: ProgramFocusOutcome,
) {
    match outcome {
        ProgramFocusOutcome::Preserved(id) => {
            bp.focus.current = Some(id);
            bp.preferred = Some(id);
            bp.focus.by_pointer = false;
            bp.focus.pause_frame();
        }
        ProgramFocusOutcome::Fallback(id) => {
            program_focus(bp, id);
        }
    }
    ctx.request_repaint();
}

fn apply_program_browser_action(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    draft: &mut CreateProgram,
    action: ProgramBrowserPick,
) -> Option<&'static str> {
    let browser = draft.browser.as_mut().expect("program view");
    let mut toast = None;
    let mut reset_scroll_focus = None;
    let mut immediate_outcome = None;
    match action {
        ProgramBrowserPick::Mode(installed) => {
            if browser.installed != installed {
                let _ = browser.select_mode(installed);
                reset_scroll_focus = Some(program_mode_id(installed));
            } else {
                immediate_outcome = browser.refresh(program_mode_id(installed));
                bp.focus.pause_frame();
            }
        }
        ProgramBrowserPick::Refresh => {
            immediate_outcome = browser.refresh(program_refresh_id());
            bp.focus.pause_frame();
        }
        ProgramBrowserPick::Up => {
            browser.up();
            reset_scroll_focus = Some(program_mode_id(false));
        }
        ProgramBrowserPick::Close => {
            draft.browser = None;
            reset_scroll_focus = Some(draft.focus_id());
        }
        ProgramBrowserPick::Folder(path) => {
            if browser.enter(&path) {
                reset_scroll_focus = Some(program_mode_id(false));
            } else {
                let _ = browser.refresh_after_change(program_refresh_id());
                toast = Some(t!("The shortcut list changed. Review it and select again."));
                reset_scroll_focus = Some(program_refresh_id());
            }
        }
        ProgramBrowserPick::Item(source, proof) => {
            if let Some(choice) = proof.verify(&source) {
                draft.chosen = Some((source, choice));
                draft.chosen_witness = Some(proof);
                draft.browser = None;
                reset_scroll_focus = Some(create_add_id());
            } else {
                let _ = browser.refresh_after_change(program_refresh_id());
                toast = Some(t!("The shortcut list changed. Review it and select again."));
                reset_scroll_focus = Some(program_refresh_id());
            }
        }
    }
    if let Some(focus) = reset_scroll_focus {
        program_focus(bp, focus);
    } else if let Some(outcome) = immediate_outcome {
        apply_program_browser_scan_outcome(bp, ctx, outcome);
    }
    ctx.request_repaint();
    toast
}

fn program_browser_ui(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    top: f32,
    draft: &mut CreateProgram,
    scope: Option<PickerWriteScope>,
) -> f32 {
    let browser = draft.browser.as_mut().expect("program view");
    if let Some(outcome) = browser.poll_scan() {
        apply_program_browser_scan_outcome(bp, ui.ctx(), outcome);
    }
    let installed = browser.installed;
    let current_dir = browser.directory.as_ref().map(|(_, dir)| dir.clone());
    let is_scanning = browser.is_scanning();
    let inline_banner = browser.inline_status_banner();
    let empty_state = browser.empty_state();
    let pending_reveal = browser.pending_reveal;
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let (x, width) = if steam_skin {
        let pane = zoo::paint_paged_subpage_chrome(
            ui.painter(),
            f.view,
            t!("Choose…"),
            &[
                (t!("Installed"), installed, false),
                (t!("Files"), !installed, false),
            ],
            s,
        );
        (pane.left(), pane.width())
    } else {
        (f.view.left() + f.pad, (f.view.width() - 2.0 * f.pad).max(1.0))
    };
    let mut y = top + 16.0 * s;
    if steam_skin {
        zoo::paint_zoo_section_heading(ui.painter(), x, &mut y, width, t!("Choose…"), true, s);
    } else {
        heading(ui, f, &mut y, t!("Choose…"));
    }
    let mut next = None;
    let mut left = x;
    let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
    let btn_row_step = if steam_skin { btn_h + 10.0 * s } else { 82.0 * s };
    let (repeat_key, pointer_busy) = ui.input(|i| {
        let repeat = i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
        }));
        (repeat, picker_pointer_busy(i))
    });
    let mut control = |bp: &mut BigPicture, id, icon, label, kind, operation| {
        let est_w = if steam_skin {
            program_browser_control_width(ui.painter(), icon, label, width, s)
        } else {
            paint::pill_width(ui, true, label, s)
        };
        if left > x && left + est_w > x + width {
            left = x; y += btn_row_step;
        }
        let before = bp.focus.controller_press_on(id);
        let (rect, hit) = if steam_skin {
            let r = Rect::from_min_size(pos2(left, y), vec2(est_w, btn_h));
            let idle = if matches!(kind, Kind::Primary) {
                zoo::ZooButtonState::PrimaryBlue
            } else {
                zoo::ZooButtonState::Idle
            };
            let h = zoo::zoo_focus_button(ui, &mut bp.focus, id, r, ui.clip_rect(), Some(icon), label, idle, false, true, s);
            (r, h)
        } else {
            button(bp, ui, f, id, pos2(left, y), 0.0, Some(icon), label, kind, None)
        };
        paint::qa_record_control(ui.painter(), rect, label);
        left = rect.right() + 12.0 * s;
        let primary_click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let fresh_controller = before && bp.recording_fresh_a && !repeat_key && !pointer_busy;
        if accepts_input(bp, ui) && hit.activated && (primary_click || fresh_controller) && next.is_none() {
            next = Some(operation);
        }
    };
    for (mode, label) in [(true, t!("Installed")), (false, t!("Files"))] {
        control(
            bp,
            program_mode_id(mode),
            icons::FOLDER,
            label,
            if installed == mode { Kind::Primary } else { Kind::Secondary },
            ProgramBrowserPick::Mode(mode),
        );
    }
    control(bp, program_refresh_id(), icons::REFRESH, t!("Refresh"), Kind::Secondary, ProgramBrowserPick::Refresh);
    if !installed && current_dir.is_some() {
        control(bp, Id::unique("bp-program-parent"), icons::BACK, t!("Parent folder"), Kind::Secondary, ProgramBrowserPick::Up);
    }
    control(bp, Id::unique("bp-program-back"), icons::BACK, t!("Back"), Kind::Secondary, ProgramBrowserPick::Close);
    y += if steam_skin { btn_h + 18.0 * s } else { 86.0 * s };
    if !installed && let Some(dir) = &current_dir {
        if steam_skin {
            let path_bar = Rect::from_min_size(pos2(x, y), vec2(width, 34.0 * s));
            zoo::paint_field_card(ui.painter(), path_bar, false, s);
            let inner = path_bar.shrink2(vec2(zoo::CARD_PAD_CSS * s, 0.0));
            let painter = ui.painter().with_clip_rect(inner);
            let galley = cover_breadcrumb_galley(&painter, dir, inner.width(), s);
            let at = pos2(inner.left(), inner.center().y);
            let text = egui::Align2::LEFT_CENTER.anchor_size(at, galley.size());
            painter.galley(
                text.min - galley.rect.min.to_vec2(),
                galley,
                zoo::ZooTypeStyle::BodySmall.spec().color,
            );
            y = path_bar.bottom() + 10.0 * s;
        } else {
            paint::line(
                ui.painter(),
                pos2(x, y + 14.0 * s),
                egui::Align2::LEFT_CENTER,
                &dir.to_string_lossy(),
                ui::widgets::font_medium(18.0 * s),
                f.t.text_dim,
                width,
            );
            y += 38.0 * s;
        }
    }
    if let Some((banner_icon, banner_label)) = inline_banner {
        let _ = paint_program_browser_status_banner(
            ui.painter(), x, &mut y, width, s, steam_skin, f.t.text_dim, banner_icon, banner_label,
        );
    }
    bp.preferred = Some(pending_reveal.unwrap_or_else(|| {
        if empty_state.is_some_and(|st| matches!(st, ProgramEmptyState::Unavailable | ProgramEmptyState::Incomplete)) {
            program_refresh_id()
        } else {
            program_mode_id(installed)
        }
    }));
    let row_h = if steam_skin { (56.0 * s).max(paint::MIN_HIT_TARGET_PX) } else { 70.0 * s };
    let row_step = if steam_skin { row_h + zoo::CARD_GAP_CSS * s } else { 80.0 * s };
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let settled = picker_page_settled(bp, ui, f);
    let mut visible = Vec::new();
    let mut focused_row_now: Option<(ProgramRow, Option<ProgramItemProof>)> = None;
    let mut reveal_rect: Option<(Id, Rect)> = None;
    if let Some(snapshot) = browser.snapshot.as_mut() {
        let snap_instance = snapshot.instance;
        let snap_revision = snapshot.revision;
        for (i, entry) in snapshot.entries.iter_mut().enumerate() {
            let id = program_entry_id(snap_instance, snap_revision, &entry.row);
            let r = Rect::from_min_size(pos2(x, y), vec2(width, row_h));
            let hit_rect = if steam_skin {
                Rect::from_center_size(
                    r.center(),
                    vec2(
                        r.width().max(paint::MIN_HIT_TARGET_PX),
                        r.height().max(paint::MIN_HIT_TARGET_PX),
                    ),
                )
            } else {
                r
            };
            let action = if matches!(entry.row, ProgramRow::Folder(_)) { t!("FOLDER") } else { t!("Select") };
            let (title, value) = snapshot.disambiguated.get(i).and_then(Option::as_ref)
                .map_or((entry.name.as_str(), action), |(title, source)| {
                    (title.as_str(), if source.is_empty() { action } else { source.as_str() })
                });
            let before = bp.focus.controller_press_on(id);
            let hit = program_row_hit(bp, ui, f, id, r, icons::FOLDER, title, value);
            if hit.focused {
                focused_row_now = Some((entry.row.clone(), entry.proof.clone()));
            }
            if pending_reveal == Some(id) {
                reveal_rect = Some((id, hit_rect));
            }
            let can_activate = !is_scanning && next.is_none();
            if let Some(picked) = program_browser_row_press(
                bp, ui, entry, snap_instance, snap_revision, id, hit_rect, clip,
                &hit, before, scope, settled, can_activate,
            ) {
                next = Some(picked);
            }
            visible.push(id);
            y += row_step;
        }
    }
    if let Some(focused) = focused_row_now
        && !is_scanning
    {
        browser.focused_row = Some(focused);
    }
    if let Some((id, rect)) = reveal_rect {
        browser.pending_reveal = None;
        if !clip.contains_rect(rect) {
            reveal_picker_control(bp, ui, id, rect, clip);
        }
    }
    if visible.is_empty() {
        let (icon, title) = empty_state.unwrap_or(ProgramEmptyState::Loading).presentation();
        empty(bp, ui, f, y, icon, title, "", None);
        y += 300.0 * s;
    } else {
        let jump = page_target(bp, f, 1, row_step, visible.iter().copied());
        apply_page_target(bp, jump);
    }
    if let Some(action) = next
        && let Some(message) = apply_program_browser_action(bp, ui.ctx(), draft, action)
    {
        f.actions.push(Action::Toast(message.into()));
    }
    y - top + 30.0 * s
}

fn create_program_ui(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, mut picker: Picker) -> f32 {
    let scope = picker_write_scope(bp, ui, f, &picker)
        .filter(|_| picker_uncontested(bp, f) && !f.y);
    let draft = picker.create_program.as_mut().expect("create picker");
    if draft.browser.is_some() {
        let height = program_browser_ui(bp, ui, f, top, draft, scope);
        bp.shortcut_picker = Some(picker);
        return height;
    }
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let (choose_hit, save_hit, cancel_hit, return_h) = if steam_skin {
        let pad_x = 30.0 * s;
        let pad_y = 26.0 * s;
        let card_w = super::steam_ui::modals::confirm_card_width(f.view, s);
        let inner_w = (card_w - pad_x * 2.0).max(200.0 * s);
        let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
        let chosen_h = if draft.chosen.is_some() { 82.0 * s } else { 0.0 };
        let btn_count = if draft.chosen.is_some() { 3.0 } else { 2.0 };
        let card_h = (pad_y * 2.0 + 44.0 * s + chosen_h + btn_count * (btn_h + zoo::MODAL_BUTTON_ROW_GAP_CSS * s))
            .min((f.view.height() - 32.0 * s).max(220.0 * s));
        let card = Rect::from_center_size(f.view.center(), vec2(card_w, card_h));
        let chrome = zoo::paint_d01_modal_shell(ui, f.view, card, 1.0, s, accepts_input(bp, ui));
        let left_x = card.left() + pad_x;
        let mut cy = card.top() + pad_y;
        let p = ui.painter().with_clip_rect(card.intersect(ui.clip_rect()));
        zoo::paint_zoo_section_heading(&p, left_x, &mut cy, inner_w, t!("Add a non-Steam game"), true, s);
        if let Some((_, app)) = &draft.chosen {
            let info_card = Rect::from_min_size(pos2(left_x, cy), vec2(inner_w, 68.0 * s));
            zoo::paint_field_card(&p, info_card, false, s);
            let pad_in = zoo::CARD_PAD_CSS * s;
            let info_w = (info_card.width() - pad_in * 2.0).max(1.0);
            zoo::paint_zoo_line(&p, pos2(info_card.left() + pad_in, info_card.top() + 12.0 * s), egui::Align2::LEFT_TOP, &app.name, zoo::ZooTypeStyle::BodyEmphasis, info_w, s);
            zoo::paint_zoo_line(&p, pos2(info_card.left() + pad_in, info_card.top() + 38.0 * s), egui::Align2::LEFT_TOP, app.exe.to_str().unwrap_or(""), zoo::ZooTypeStyle::Caption, info_w, s);
            cy = info_card.bottom() + 14.0 * s;
        }
        bp.preferred = Some(draft.focus_id());
        let clip = card.intersect(ui.clip_rect());
        let mut row = |bp: &mut BigPicture, id, icon, label, idle| {
            let r = Rect::from_min_size(pos2(left_x, cy), vec2(inner_w, btn_h));
            let hit = zoo::zoo_focus_button(ui, &mut bp.focus, id, r, clip, Some(icon), label, idle, false, true, s);
            let semantic = if id == create_choose_id() { t!("Select") }
                else if id == create_add_id() { t!("Confirm") } else { label };
            paint::qa_record_control(ui.painter(), r, semantic);
            cy = r.bottom() + zoo::MODAL_BUTTON_ROW_GAP_CSS * s;
            hit.activated && accepts_input(bp, ui)
        };
        let choose = row(bp, create_choose_id(), icons::FOLDER, t!("Choose…"), zoo::ZooButtonState::Idle);
        let save = draft.chosen.is_some() && row(bp, create_add_id(), icons::PLUS, t!("Add"), zoo::ZooButtonState::PrimaryBlue);
        let cancel = row(bp, Id::unique("bp-program-cancel"), icons::BACK, t!("Cancel"), zoo::ZooButtonState::Idle)
            || (chrome.dismissed_outside && accepts_input(bp, ui));
        (choose, save, cancel, f.view.height())
    } else {
        let x = f.view.left() + f.pad;
        let mut y = top + 16.0 * s;
        heading(ui, f, &mut y, t!("Add a non-Steam game"));
        if let Some((_, app)) = &draft.chosen {
            let width = (f.view.width() - 2.0 * f.pad).max(1.0);
            for value in [app.name.as_str(), app.exe.to_str().unwrap_or("")] {
                paint::line(ui.painter(), pos2(x, y), egui::Align2::LEFT_TOP, value,
                    ui::widgets::font_semibold(18.0 * s), SpPalette::HIGH_EMPHASIS, width);
                y += 32.0 * s;
            }
        }
        bp.preferred = Some(draft.focus_id());
        let mut row = |bp: &mut BigPicture, id, icon, label, kind| {
            let (r, hit) = button(bp, ui, f, id, pos2(x, y), 0.0, Some(icon), label, kind, None);
            // The QA exporter accepts a fixed privacy allowlist. These public
            // semantic actions, unlike a filename or translated picker prompt, are on it.
            let semantic = if id == create_choose_id() { t!("Select") }
                else if id == create_add_id() { t!("Confirm") } else { label };
            paint::qa_record_control(ui.painter(), r, semantic);
            y = r.bottom() + 12.0 * s;
            hit.activated && accepts_input(bp, ui)
        };
        let choose = row(bp, create_choose_id(), icons::FOLDER, t!("Choose…"), Kind::Secondary);
        let save = draft.chosen.is_some() && row(bp, create_add_id(), icons::PLUS, t!("Add"), Kind::Primary);
        let cancel = row(bp, Id::unique("bp-program-cancel"), icons::BACK, t!("Cancel"), Kind::Secondary);
        (choose, save, cancel, y - top + 30.0 * s)
    };
    if cancel_hit {
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
    } else if choose_hit {
        let browser = ProgramBrowser::open(f.app._rt.handle().clone(), ui.ctx().clone());
        program_focus(bp, program_mode_id(browser.installed));
        draft.browser = Some(browser);
        bp.shortcut_picker = Some(picker);
    } else if save_hit && detail_input_allowed(bp, ui, f)
        && let Some((source, chosen)) = &draft.chosen
    {
        let verified = draft.chosen_witness.as_ref().map_or_else(
            || source.choice().as_ref() == Some(chosen),
            |proof| proof.verify(source).as_ref() == Some(chosen),
        );
        let result = if !verified {
            draft.chosen = None;
            draft.chosen_witness = None;
            program_focus(bp, create_choose_id());
            Some(Err(t!("The shortcut list changed. Review it and select again.")))
        } else {
            with_library(f.app, f.actions, |lib, ctx| {
                active_shortcut_count(lib, ctx.state, picker.owner)?;
                if let ProgramSource::File { path, .. } = source
                    && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("desktop")) {
                    return Some(lib.add_bp_program(picker.owner, &chosen.exe));
                }
                // Reuse Aurora's local-only argv storage, without Steam identity
                // or visibility provenance. No VDF or Steam API is touched.
                let item = Shortcut { name: chosen.name.clone(), exe: chosen.exe.to_str()?.to_owned(),
                    launch_options: program_args(&chosen.args), hidden: true, ..Default::default() };
                if lib.import_shortcuts(vec![item]) == 0 { return Some(Err(t!("Already imported"))); }
                lib.shortcut_rows(ctx).last().map(|r| Ok(r.key))
            }).flatten()
        };
        match result {
            Some(Ok(key)) => finish_create_program(bp, picker, Some(key)),
            Some(Err(message)) => {
                bp.shortcut_picker = Some(picker);
                f.actions.push(Action::Toast(message.into()));
            }
            None => finish_create_program(bp, picker, None),
        }
    } else {
        bp.shortcut_picker = Some(picker);
        return return_h;
    }
    ui.ctx().request_repaint();
    return_h
}

fn finish_create_program(bp: &mut BigPicture, mut picker: Picker, created: Option<Id>) {
    let Some(draft) = picker.create_program.take() else { return };
    bp.library_query.clear();
    bp.library_search_open = false;
    bp.focus.current = None;
    bp.focus.pause_frame();
    bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
    if let (Some(parent), Some(session)) = (draft.parent, picker.write_session)
        && bp.active && bp.page() == Page::Tab(Tab::Library)
        && bp.steam_library_tab == super::steam_ui::library::LibraryTab::NonSteam
        && parent.scope.parent.visit == bp.page_since.to_bits()
        && parent.scope.parent.epoch == bp.page_focus_epoch
    {
        // The viewport lookup also takes the Context lock. Resolve it before
        // acquiring data_mut, exactly as the import-picker return does.
        let slot = library_return_slot(&draft.ctx);
        draft.ctx.data_mut(|data| data.insert_temp(slot, LibraryImportReturn {
            scope: parent.scope, origin: LibraryShortcutReturnOrigin::Program { created, session },
            query: picker.previous_query, scroll: parent.scroll,
        }));
        draft.ctx.request_repaint();
    }
}

pub(super) fn close_picker(bp: &mut BigPicture) -> bool {
    // The host also calls close_picker on leave/page changes. Only an actual
    // B/Escape edge in this input frame descends the nested browser back stack.
    let library = bp.active && bp.page() == Page::Tab(Tab::Library);
    let flash = bp.flash;
    if library && let Some(draft) = bp.shortcut_picker.as_mut().and_then(|p| p.create_program.as_mut())
        && draft.browser.is_some()
        && flash.is_some_and(|(p, at)| p == super::input::Press::B && at == draft.ctx.input(|i| i.time))
        && draft.last_back_frame != Some(draft.ctx.cumulative_frame_nr()) {
        draft.last_back_frame = Some(draft.ctx.cumulative_frame_nr());
        let focus = if draft.browser.as_mut().is_some_and(ProgramBrowser::up) { program_mode_id(false) }
            else { draft.browser = None; draft.focus_id() };
        draft.ctx.request_repaint();
        program_focus(bp, focus);
        return true;
    }
    let Some(picker) = bp.shortcut_picker.take() else { return false };
    if picker.create_program.is_some() {
        finish_create_program(bp, picker, None);
        return true;
    }
    if let Some(parent) = picker.library_parent {
        // This entry point also runs on page departure. Only stage a return
        // inside the original visit, and let the live parent validate login
        // and the currently painted source before it restores anything.
        let visit = parent.ticket.scope.parent;
        bp.library_query.clear();
        bp.library_search_open = false;
        bp.focus.current = None;
        bp.focus.pause_frame();
        bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
        if library && bp.steam_library_tab == super::steam_ui::library::LibraryTab::NonSteam
            && visit.visit == bp.page_since.to_bits() && visit.epoch == bp.page_focus_epoch
        {
            let slot = library_return_slot(&parent.ctx);
            parent.ctx.data_mut(|d| d.insert_temp(slot, LibraryImportReturn {
                scope: parent.ticket.scope, origin: LibraryShortcutReturnOrigin::Import(parent.ticket.source),
                query: picker.previous_query, scroll: parent.scroll,
            }));
            parent.ctx.request_repaint();
        }
        return true;
    }
    if let Some(parent) = picker.cover_browser.as_ref().and_then(|browser| browser.manage_parent.as_ref()) {
        // The picker shares the scroll slot with Manage. Only its exact
        // opening visit may restore it; a page departure is not a Back.
        if parent.is_current(bp) {
            bp.library_query = picker.previous_query;
            bp.library_search_open = false;
            let scroller = bp.scroller("page");
            *scroller = Default::default();
            scroller.pos = parent.scroll_pos;
            scroller.target = parent.scroll_target;
            let opener = parent.visit.detail_control("manage", "cover");
            bp.focus.current = Some(opener);
            bp.focus.by_pointer = false;
            bp.focus.pause_frame();
            bp.preferred = Some(opener);
            let frame = parent.ctx.cumulative_frame_nr();
            let marker = shortcut_cover_return_key(&parent.ctx);
            parent.ctx.data_mut(|data| data.insert_temp(marker, frame));
            parent.ctx.request_repaint();
        }
        return true;
    }
    bp.library_query = picker.previous_query;
    bp.library_search_open = false;
    bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
    if bp.page() == Page::Tab(Tab::Library) {
        bp.focus.current = Some(
            picker
                .cover_browser
                .map(|b| b.target_key)
                .unwrap_or_else(import_id),
        );
    }
    true
}

// A picker write belongs to this account's original login and this view.
// The witness stays in the actual Picker/entry, not egui state shared by
// different visits or by the already-guarded shortcut detail routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PickerWriteScope {
    owner: u64,
    login: (u64, u64),
    visit: u64,
    epoch: u64,
    viewport: egui::ViewportId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ImportSelection {
    origin: Option<LibraryImportTicket>,
    revision: u64,
    query: String,
    selected: Vec<ImportSourceKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CoverChoice {
    revision: u64,
    draft: crate::builtin::library::ShortcutPropertyDraft,
    path: PathBuf,
    version: CoverSourceVersion,
}

#[derive(Clone)]
struct PickerGesture<T> {
    scope: PickerWriteScope,
    target: T,
    rect: Rect,
    clip: Rect,
    frame: u64,
    focused: bool,
    down: Option<super::RecordingContactDown>,
}

impl<T: PartialEq> PickerGesture<T> {
    fn continues(&self, scope: PickerWriteScope, target: &T, rect: Rect, clip: Rect, frame: u64) -> bool {
        self.scope == scope && &self.target == target && self.rect == rect && self.clip == clip
            && self.frame.checked_add(1) == Some(frame)
            && super::recording_full_rect(rect, clip)
    }
}

fn picker_session(f: &Frame) -> (u64, u64) {
    (f.app.qam_identity_epochs().0, f.app.state.launch_epoch)
}

fn picker_write_scope(bp: &BigPicture, ui: &Ui, f: &Frame, picker: &Picker) -> Option<PickerWriteScope> {
    let login = picker_session(f);
    (picker.write_session == Some(login) && picker.owner != 0
        && super::identity::viewer(&f.app.state) == Some(picker.owner)
        && detail_input_allowed(bp, ui, f) && bp.game_gear_menu.is_none()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard()).then_some(PickerWriteScope {
        owner: picker.owner, login, visit: bp.page_since.to_bits(), epoch: bp.page_focus_epoch,
        viewport: ui.ctx().viewport_id(),
    })
}

fn picker_page_settled(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> bool {
    let manual = ui.input(|i| shortcut_manual_scroll(f.stick_scroll, i));
    let scroll = bp.scroller("page");
    !manual && (scroll.pos - scroll.target).abs() < 0.5
}

// Options and the host's B/OSK/navigation owners take precedence over a
// same-batch write. B is isolated by the host before it routes the picker.
fn picker_uncontested(bp: &BigPicture, f: &Frame) -> bool {
    !f.start && !f.x && !f.lt && !f.rt && !f.lb && !f.rb && bp.focus.last_dir.is_none()
}

fn picker_pointer_busy(i: &egui::InputState) -> bool {
    i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released()
        || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }))
}

#[allow(clippy::too_many_arguments)]
fn picker_visible_press<T: PartialEq>(
    bp: &BigPicture,
    ui: &Ui,
    history: &mut Option<PickerGesture<T>>,
    candidate: Option<(PickerWriteScope, T)>,
    rect: Rect,
    clip: Rect,
    hit: &super::focus::Hit,
    controller_before: bool,
    settled: bool,
) -> bool {
    let previous = history.take();
    let Some((scope, target)) = candidate.filter(|_| settled && !bp.focus.moved
        && super::recording_full_rect(rect, clip)
        && hit.response.as_ref().is_some_and(|r| r.enabled() && r.rect == rect && r.interact_rect == rect))
    else { return false };
    let frame = ui.ctx().cumulative_frame_nr();
    let prior = previous.as_ref().filter(|p| p.continues(scope, &target, rect, clip, frame));
    let pad = bp.recording_fresh_a;
    let (down, released, pad_confirm) = ui.input(|i| {
        let (down, released) = super::recording_contact_edges(&i.events, rect,
            prior.and_then(|p| p.down), prior.is_some() && !controller_before && !pad);
        let repeat = i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
        }));
        (down, released, controller_before && pad && hit.focused && !picker_pointer_busy(i) && !repeat)
    });
    let click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let allowed = prior.is_some_and(|p| picker_accepts_press(
        hit.activated, p.focused, click, pad_confirm, released));
    *history = Some(PickerGesture { scope, target, rect, clip, frame, focused: hit.focused, down });
    allowed
}

fn picker_accepts_press(
    activated: bool, previously_focused: bool, primary_click: bool, fresh_a: bool, same_release: bool,
) -> bool {
    activated && ((!primary_click && fresh_a && previously_focused) || (primary_click && same_release))
}

fn picker_accepts_y(requested: bool, same_selection: bool, settled: bool, moved: bool, competing_press: bool) -> bool {
    requested && same_selection && settled && !moved && !competing_press
}

fn reveal_picker_control(bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, clip: Rect) {
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    if rect.is_positive() && clip.is_positive() {
        let scroll = bp.scroller("page");
        let y = rect.top() - clip.top() + scroll.pos;
        scroll.reveal(y, y + rect.height(), clip.height(), 0.0);
    }
    ui.ctx().request_repaint();
}

#[cfg(test)]
mod w34_picker_write_tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton};

    fn scope() -> PickerWriteScope {
        PickerWriteScope { owner: 7, login: (3, 4), visit: 11, epoch: 12, viewport: egui::ViewportId::ROOT }
    }

    fn selection(program: &str) -> ImportSelection {
        ImportSelection { origin: None, revision: 5, query: "synthetic".into(),
            selected: vec![ImportSourceKey(Id::new(program))] }
    }

    #[test]
    fn import_requires_adjacent_visible_unchanged_scope_selection_and_fresh_press() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 160.0));
        let rect = Rect::from_min_max(pos2(24.0, 40.0), pos2(176.0, 80.0));
        let old = PickerGesture { scope: scope(), target: selection("original"), rect, clip,
            frame: 30, focused: true, down: None };
        assert!(old.continues(scope(), &selection("original"), rect, clip, 31));
        for moved in [rect.translate(vec2(0.0, 141.0)), rect.translate(vec2(0.0, 121.0)),
            rect.translate(vec2(0.0, 2.0))]
        {
            assert!(!old.continues(scope(), &selection("original"), moved, clip, 31));
        }
        assert!(!old.continues(scope(), &selection("replacement"), rect, clip, 31));
        let revised = ImportSelection { revision: 6, ..selection("original") };
        assert!(!old.continues(scope(), &revised, rect, clip, 31));
        for changed in [PickerWriteScope { owner: 8, ..scope() }, PickerWriteScope { login: (4, 4), ..scope() },
            PickerWriteScope { epoch: 13, ..scope() }, PickerWriteScope { visit: 12, ..scope() }]
        {
            assert!(!old.continues(changed, &selection("original"), rect, clip, 31));
        }
        assert!(!old.continues(scope(), &selection("original"), rect, clip, 32));
        // Held/repeat or Direction+A do not supply the router's fresh A
        // witness; an auto-reveal then needs a new press on the settled row.
        assert!(!picker_accepts_press(true, true, false, false, false));
        assert!(!picker_accepts_press(true, false, false, true, false));
        assert!(picker_accepts_press(true, true, false, true, false));
    }

    #[test]
    fn picker_pointer_contact_requires_a_continuous_visible_control() {
        let rect = Rect::from_min_max(pos2(20.0, 30.0), pos2(180.0, 90.0));
        let button = |pressed| Event::PointerButton { pos: rect.center(),
            button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let (held, _) = super::super::recording_contact_edges(&[button(true)], rect, None, true);
        assert!(held.is_some());
        let (_, released) = super::super::recording_contact_edges(&[button(false)], rect, held, false);
        assert!(!picker_accepts_press(true, true, true, false, released));
        let (_, released) = super::super::recording_contact_edges(&[button(false)], rect, held, true);
        assert!(picker_accepts_press(true, true, true, false, released));
        let (_, again) = super::super::recording_contact_edges(&[button(false)], rect, None, true);
        assert!(!picker_accepts_press(true, true, true, false, again));
    }

    #[test]
    fn explicit_y_keeps_its_own_route_without_reusing_unstable_selection() {
        assert!(picker_accepts_y(true, true, true, false, false));
        assert!(!picker_accepts_y(true, false, true, false, false));
        assert!(!picker_accepts_y(true, true, false, false, false));
        assert!(!picker_accepts_y(true, true, true, true, false));
        assert!(!picker_accepts_y(true, true, true, false, true));
        assert!(!picker_accepts_y(false, true, true, false, false));
    }

    #[test]
    fn replaced_preview_cannot_publish_and_fresh_version_can() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let source = root.join("fixture.png");
        let store = root.join("store");
        std::fs::write(&source, b"\x89PNG\r\n\x1a\noriginal").unwrap();
        let preview = CoverSourceVersion::of(&std::fs::symlink_metadata(&source).unwrap()).unwrap();
        std::fs::write(&source, b"\x89PNG\r\n\x1a\nreplacement").unwrap();
        let roots = [root];
        assert!(publish_cover_to_aurora_store(&source, &roots, &store, Some(preview)).is_err());
        assert!(!store.exists());
        let new = CoverSourceVersion::of(&std::fs::symlink_metadata(&source).unwrap()).unwrap();
        let cover = publish_cover_to_aurora_store(&source, &roots, &store, Some(new)).unwrap();
        assert_eq!(std::fs::read(cover).unwrap(), b"\x89PNG\r\n\x1a\nreplacement");
        assert_eq!(std::fs::read_dir(store).unwrap().count(), 1);
    }
}

fn cover_breadcrumb_galley(
    painter: &egui::Painter,
    path: &Path,
    width: f32,
    scale: f32,
) -> std::sync::Arc<egui::Galley> {
    let layout = |text: &str| {
        let mut job = zoo::ZooTypeStyle::BodySmall.layout_job(text, width, scale);
        job.wrap.break_anywhere = true;
        painter.layout_job(job)
    };
    let full = layout(&path.to_string_lossy());
    if !full.elided {
        return full;
    }
    // A long common prefix can hide which folder the picker is in. Keep the
    // actual leaf, plus its immediate parent if both fit. This is paint only.
    let Some(leaf) = path.file_name() else { return full };
    let leaf = leaf.to_string_lossy();
    let sep = std::path::MAIN_SEPARATOR;
    if let Some(parent) = path.parent().and_then(Path::file_name) {
        let compact = layout(&format!("…{sep}{}{sep}{leaf}", parent.to_string_lossy()));
        if !compact.elided {
            return compact;
        }
    }
    layout(&format!("…{sep}{leaf}"))
}

fn cover_browser_ui(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, mut picker: Picker) -> f32 {
    let mut browser = picker.cover_browser.take().expect("cover browser is open");
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let root_labels: Vec<String> = browser.roots.iter().map(|r| r.label.clone()).collect();
    let (left, width) = if steam_skin {
        let rail_tabs: Vec<(&str, bool, bool)> = root_labels
            .iter()
            .enumerate()
            .map(|(idx, label)| (label.as_str(), idx == browser.active_root, false))
            .collect();
        let pane = zoo::paint_paged_subpage_chrome(ui.painter(), f.view, t!("Custom cover"), &rail_tabs, s);
        (pane.left(), pane.width())
    } else {
        (f.view.left() + f.pad, f.view.width() - 2.0 * f.pad)
    };
    let mut y = top + 16.0 * s;
    let title = format!("{} · {}", t!("Custom cover"), browser.target_name);
    if steam_skin {
        zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, &title, true, s);
    } else {
        heading(ui, f, &mut y, &title);
    }

    let mut x = left;
    let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
    let btn_row_step = if steam_skin { btn_h + 10.0 * s } else { 82.0 * s };
    let mut control = |bp: &mut BigPicture, key: &str, icon: &str, label: &str, kind: Kind| {
        let est_w = if steam_skin {
            let text = format!("{icon}  {label}");
            (paint::text_width(ui.painter(), &text, ui::widgets::font(16.0 * s)) + zoo::BUTTON_PAD_X_CSS * 2.0 * s)
                .max(zoo::BUTTON_MIN_WIDTH_CSS * s)
                .min(width)
        } else {
            paint::pill_width(ui, true, label, s)
        };
        if x > left && x + est_w > left + width {
            x = left;
            y += btn_row_step;
        }
        let id = Id::unique(("bp-cover-nav", key));
        let (r, hit) = if steam_skin {
            let rect = Rect::from_min_size(pos2(x, y), vec2(est_w, btn_h));
            let idle = if matches!(kind, Kind::Primary) {
                zoo::ZooButtonState::PrimaryBlue
            } else {
                zoo::ZooButtonState::Idle
            };
            let h = zoo::zoo_focus_button(ui, &mut bp.focus, id, rect, ui.clip_rect(), Some(icon), label, idle, false, true, s);
            (rect, h)
        } else {
            button(bp, ui, f, id, pos2(x, y), 0.0, Some(icon), label, kind, None)
        };
        x = r.right() + 14.0 * s;
        hit.activated && accepts_input(bp, ui)
    };

    if browser.can_go_up() && control(bp, "up", icons::BACK, t!("Parent folder"), Kind::Secondary) {
        browser.go_up();
        picker.cover_browser = Some(browser);
        bp.shortcut_picker = Some(picker);
        bp.focus.pause_frame();
        bp.focus.current = None;
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }

    for (idx, label) in root_labels.iter().enumerate() {
        let kind = if idx == browser.active_root { Kind::Primary } else { Kind::Secondary };
        let key = format!("root-{idx}");
        if control(bp, &key, icons::FOLDER, label, kind) && idx != browser.active_root {
            browser.select_root(idx);
            picker.cover_browser = Some(browser);
            bp.shortcut_picker = Some(picker);
            bp.focus.pause_frame();
            bp.focus.current = None;
            *bp.scroller("page") = Default::default();
            ui.ctx().request_repaint();
            return 0.0;
        }
    }

    if control(bp, "refresh", icons::REFRESH, t!("Refresh"), Kind::Secondary) {
        browser.reload();
        picker.cover_browser = Some(browser);
        bp.shortcut_picker = Some(picker);
        bp.focus.pause_frame();
        bp.focus.current = None;
        ui.ctx().request_repaint();
        return 0.0;
    }

    if control(bp, "cancel", icons::BACK, t!("Cancel"), Kind::Secondary) {
        picker.cover_browser = Some(browser);
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
        ui.ctx().request_repaint();
        return 0.0;
    }

    y += if steam_skin { btn_h + 16.0 * s } else { 88.0 * s };
    if !browser.current_dir.as_os_str().is_empty() {
        if steam_skin {
            let path_card = Rect::from_min_size(pos2(left, y), vec2(width, 34.0 * s));
            zoo::paint_field_card(ui.painter(), path_card, false, s);
            let inner = path_card.shrink2(vec2(zoo::CARD_PAD_CSS * s, 0.0));
            let painter = ui.painter().with_clip_rect(inner);
            let galley = cover_breadcrumb_galley(&painter, &browser.current_dir, inner.width(), s);
            let at = pos2(inner.left(), inner.center().y);
            let text = egui::Align2::LEFT_CENTER.anchor_size(at, galley.size());
            painter.galley(text.min - galley.rect.min.to_vec2(), galley,
                zoo::ZooTypeStyle::BodySmall.spec().color);
            y = path_card.bottom() + 10.0 * s;
        } else {
            paint::line(
                ui.painter(),
                pos2(left, y + 14.0 * s),
                egui::Align2::LEFT_CENTER,
                &browser.current_dir.to_string_lossy(),
                ui::widgets::font_medium(18.0 * s),
                f.t.text_dim,
                width,
            );
            y += 40.0 * s;
        }
    }

    let mut visible = Vec::new();
    let mut next_dir: Option<PathBuf> = None;
    let mut picked_image = None;
    let scope = picker_write_scope(bp, ui, f, &picker)
        .filter(|_| picker_uncontested(bp, f) && !f.y);
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let settled = picker_page_settled(bp, ui, f);
    for (index, entry) in browser.entries.iter_mut().enumerate() {
        let id = Id::unique(("bp-cover-entry", picker.owner, browser.revision, index));
        if visible.is_empty() {
            bp.preferred = Some(id);
        }
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s));
        if entry.is_dir {
            if shortcut_hit(bp, ui, f, id, rect, icons::FOLDER, &entry.name, t!("FOLDER")) {
                next_dir = Some(entry.path.clone());
            }
        } else {
            if !entry.preview_started && ui.clip_rect().intersects(rect) {
                // The file URL is reused by the loader even after a refresh.
                // Retire old cached artwork once per listed/painted preview.
                if let Some(url) = &entry.preview_url { ui.ctx().forget_image(url); }
                entry.preview_started = true;
            }
            let before = bp.focus.controller_press_on(id);
            let hit = shortcut_game_row(bp, ui, f, id, rect, icons::FOLDER,
                entry.preview_url.as_deref(), &entry.name, t!("Select"));
            let candidate = scope.filter(|_| super::recording_full_rect(rect, clip))
                .zip(browser.expected.as_ref()).zip(entry.source_version)
                .map(|((scope, draft), version)| (scope, CoverChoice {
                    revision: browser.revision, draft: draft.clone(), path: entry.path.clone(), version,
                }));
            let selected = picker_visible_press(bp, ui, &mut entry.gesture, candidate, rect, clip, &hit, before, settled);
            if let (true, Some(version)) = (selected, entry.source_version) {
                picked_image = Some((entry.path.clone(), version));
            } else if scope.is_some() && before && bp.recording_fresh_a && hit.activated
                && !ui.input(picker_pointer_busy)
            {
                reveal_picker_control(bp, ui, id, rect, clip);
            }
        }
        y += 86.0 * s;
        visible.push(id);
    }

    if let Some(dir) = next_dir {
        browser.enter_dir(dir);
        picker.cover_browser = Some(browser);
        bp.shortcut_picker = Some(picker);
        bp.focus.pause_frame();
        bp.focus.current = None;
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }

    if let Some((image_path, source_version)) = picked_image {
        let allowed = browser.root_paths();
        let target_key = browser.target_key;
        let Some(expected) = browser.expected.clone() else {
            picker.cover_browser = Some(browser);
            bp.shortcut_picker = Some(picker);
            close_picker(bp);
            return 0.0;
        };
        let still_current = with_library(f.app, f.actions, |lib, ctx| {
            active_shortcut_count(lib, ctx.state, picker.owner).is_some()
                && lib.shortcut_property_draft(picker.owner, target_key).as_ref() == Some(&expected)
        }).unwrap_or(false);
        if !still_current {
            picker.cover_browser = Some(browser);
            bp.shortcut_picker = Some(picker);
            close_picker(bp);
            f.actions.push(Action::Toast(t!("No matching games").into()));
            return 0.0;
        }
        let result = aurora_custom_covers_dir()
            .and_then(|root| owner_cover_store(&root, picker.owner))
            .ok_or("Invalid cover image path.")
            .and_then(|store_dir| publish_cover_to_aurora_store(&image_path, &allowed, &store_dir, Some(source_version)));
        match result {
            Ok(stored_path) => {
                let raw = stored_path.to_string_lossy().into_owned();
                let mut ok = false;
                with_library(f.app, f.actions, |lib, ctx| {
                    if active_shortcut_count(lib, ctx.state, picker.owner).is_none() { return; }
                    let mut next = expected.values.clone();
                    next.cover = Some(Some(raw.clone()));
                    match lib.commit_shortcut_properties(&expected, next) {
                        Ok(_) => {
                            ok = true;
                            ctx.toast(t!("Custom cover updated."));
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "Failed to update shortcut custom cover");
                            ctx.toast(crate::builtin::library::format_generic_io_error(err));
                        }
                    }
                });
                picker.cover_browser = Some(browser);
                bp.shortcut_picker = Some(picker);
                if ok {
                    close_picker(bp);
                }
                ui.ctx().request_repaint();
                return 0.0;
            }
            Err(err) => {
                tracing::warn!(error = %err, "Rejected custom cover image selection");
                f.actions.push(Action::Toast(crate::builtin::library::format_generic_io_error(err)));
            }
        }
    }

    if visible.is_empty() {
        bp.preferred = Some(Id::unique(("bp-cover-nav", "cancel")));
        empty(bp, ui, f, y, icons::FOLDER, t!("No images or folders"), "", None);
        y += 340.0 * s;
    } else {
        let jump = page_target(bp, f, 1, 86.0 * s, visible.iter().copied());
        apply_page_target(bp, jump);
    }

    picker.cover_browser = Some(browser);
    bp.shortcut_picker = Some(picker);
    y - top + 30.0 * s
}

pub(super) fn picker(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let mut picker = bp.shortcut_picker.take().expect("picker is open");
    let stale_parent = picker.library_parent.as_ref().is_some_and(|parent| {
        super::screens::library_import_scope(bp, ui, f) != Some(parent.ticket.scope)
    });
    let stale_program = picker.create_program.as_ref().is_some_and(|draft| {
        picker.write_session != Some(picker_session(f)) || draft.parent.is_none_or(|parent|
            super::screens::library_import_scope(bp, ui, f) != Some(parent.scope))
    });
    if stale_parent || stale_program || f.app.demo || with_library(f.app, f.actions, |lib, ctx|
        active_shortcut_count(lib, ctx.state, picker.owner)).flatten().is_none()
    {
        // Never restore another account's filter.
        bp.library_query.clear();
        bp.library_search_open = false;
        bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
        bp.focus.pause_frame();
        bp.focus.current = None;
        ui.ctx().request_repaint();
        return 0.0;
    }
    if picker.cover_browser.is_some() {
        return cover_browser_ui(bp, ui, f, top, picker);
    }
    if picker.create_program.is_some() {
        return create_program_ui(bp, ui, f, top, picker);
    }
    let opening = if picker.library_opening.is_some() && accepts_input(bp, ui) {
        picker.library_opening_frame = Some(ui.ctx().cumulative_frame_nr());
        picker.library_opening.take()
    } else { None };
    let transitioning = picker.library_opening.is_some()
        || picker.library_opening_frame == Some(ui.ctx().cumulative_frame_nr());
    if transitioning { bp.focus.pause_frame(); }
    let open_search = !transitioning && f.x && accepts_input(bp, ui);
    if open_search {
        bp.focus.pause_frame();
    }
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let (left, width) = if steam_skin {
        let pane = zoo::paint_paged_subpage_chrome(
            ui.painter(),
            f.view,
            t!("Non-Steam"),
            &[(t!("Import from Steam"), true, false)],
            s,
        );
        (pane.left(), pane.width())
    } else {
        (f.view.left() + f.pad, f.view.width() - 2.0 * f.pad)
    };
    let mut y = top + 16.0 * s;
    if steam_skin {
        zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, t!("Import from Steam"), true, s);
    } else {
        heading(ui, f, &mut y, t!("Import from Steam"));
    }

    let count = picker.selected().count();
    let confirm = t!("Import {n}", n = count);
    let query = Query::new(&bp.library_query);
    let mut x = left;
    let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
    let btn_row_step = if steam_skin { btn_h + 10.0 * s } else { 82.0 * s };
    let mut import_control = None;
    let mut control = |bp: &mut BigPicture, key: &str, icon: &str, label: &str, kind: Kind| {
        let est_w = if steam_skin {
            let text = format!("{icon}  {label}");
            (paint::text_width(ui.painter(), &text, ui::widgets::font(16.0 * s)) + zoo::BUTTON_PAD_X_CSS * 2.0 * s)
                .max(zoo::BUTTON_MIN_WIDTH_CSS * s)
                .min(width)
        } else {
            paint::pill_width(ui, true, label, s)
        };
        if x > left && x + est_w > left + width {
            x = left;
            y += btn_row_step;
        }
        let id = Id::unique(("bp-pick", key));
        let before = key == "import" && bp.focus.controller_press_on(id);
        let (r, hit) = if steam_skin {
            let rect = Rect::from_min_size(pos2(x, y), vec2(est_w, btn_h));
            let idle = match kind {
                Kind::Primary => zoo::ZooButtonState::PrimaryBlue,
                Kind::Muted => zoo::ZooButtonState::MutedSecondary,
                _ => zoo::ZooButtonState::Idle,
            };
            let h = zoo::zoo_focus_button(ui, &mut bp.focus, id, rect, ui.clip_rect(), Some(icon), label, idle, false, true, s);
            (rect, h)
        } else {
            button(bp, ui, f, id, pos2(x, y), 0.0, Some(icon), label, kind, None)
        };
        x = r.right() + 14.0 * s;
        let activated = hit.activated && !transitioning && accepts_input(bp, ui);
        if key == "import" {
            let min = paint::MIN_HIT_TARGET_PX;
            let rect = if steam_skin {
                Rect::from_center_size(r.center(), vec2(r.width().max(min), r.height().max(min)))
            } else { r };
            import_control = Some((id, rect, hit, before));
        }
        activated
    };
    control(bp, "import", icons::DOWNLOAD, &confirm, if count == 0 { Kind::Muted } else { Kind::Primary });
    let mut selection_changed = false;
    let mut available = picker.entries.iter().filter(|e| !e.added && e.matches(&query)).peekable();
    if available.peek().is_some() {
        let all = available.all(|e| e.selected);
        let label = if all { t!("Deselect all") } else { t!("Select all") };
        if control(bp, "select", icons::CHECK, label, Kind::Secondary) {
            selection_changed = true;
            picker.select_visible(&query, !all);
            ui.ctx().request_repaint();
        }
    }
    let search = control(bp, "search", icons::SEARCH, t!("Filter"), Kind::Secondary);
    let refresh = control(bp, "refresh", icons::REFRESH, t!("Refresh"), Kind::Secondary);
    let cancel = control(bp, "cancel", icons::BACK, t!("Cancel"), Kind::Secondary);
    if search || open_search {
        bp.library_search_open = true;
        bp.osk.reset_focus();
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
    }
    if cancel {
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
        ui.ctx().request_repaint();
        return 0.0;
    }
    if refresh && !selection_changed && !bp.library_search_open {
        if let Some(fresh) = with_library(f.app, f.actions, |lib, ctx|
            active_shortcut_count(lib, ctx.state, picker.owner).map(|_| lib.steam_shortcuts(ctx))).flatten()
            && let Some(hint) = picker.refresh(fresh, &query)
        {
            f.actions.push(Action::Toast(hint.into()));
        }
        bp.shortcut_picker = Some(picker);
        bp.focus.pause_frame();
        bp.focus.current = None;
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }
    y = library_search_box(bp, ui, f, y + if steam_skin { btn_h + 18.0 * s } else { 94.0 * s });
    let cleared = bp.library_query.is_empty() && !query.is_empty();
    let reveal = match opening {
        Some(ImportOrigin::Card(key)) => picker.unique_unimported(key),
        _ => picker.reveal.take(),
    };
    let mut visible = Vec::new();
    // Render in relevance order, but keep the stable original index for focus/selection/refresh.
    let order = super::search_rank::ranked_shortcut_indices(&bp.library_query,
        picker.entries.iter().enumerate().map(|(i, e)| (i, e.name.as_str(), e.label.as_str())));
    let pick_row_h = if steam_skin { (56.0 * s).max(paint::MIN_HIT_TARGET_PX) } else { 66.0 * s };
    let pick_row_step = if steam_skin { pick_row_h + zoo::CARD_GAP_CSS * s } else { 76.0 * s };
    for index in order {
        let entry = &mut picker.entries[index];
        // A pointer press from before the refresh cannot select a new row at the same index.
        let id = Id::unique(("bp-shortcut-pick", picker.owner, picker.revision, index));
        if visible.is_empty() || reveal == Some(index) {
            bp.preferred = Some(id);
        }
        let (icon, status) = if entry.added {
            (icons::CHECK, t!("Already imported"))
        } else if entry.selected {
            (icons::CHECK, t!("Selected"))
        } else if entry.shortcut.hidden {
            (icons::CIRCLE, t!("hidden in Steam"))
        } else {
            (icons::CIRCLE, t!("Select"))
        };
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, pick_row_h));
        let label = if entry.label.is_empty() { &entry.name } else { &entry.label };
        let activated = if steam_skin {
            if !ui.clip_rect().intersects(rect) {
                let h = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
                if h.focused {
                    bp.focus.hide_ring();
                }
                false
            } else {
                zoo::zoo_checkbox_row(
                    ui,
                    &mut bp.focus,
                    id,
                    rect,
                    ui.clip_rect(),
                    label,
                    status,
                    entry.selected || entry.added,
                    s,
                )
                .activated
                    && accepts_input(bp, ui)
            }
        } else {
            shortcut_hit(bp, ui, f, id, rect, icon, label, status)
        };
        if activated && !transitioning && reveal.is_none() && !cleared {
            selection_changed = true;
            if entry.added {
                f.actions.push(Action::Toast(t!("Already imported. Edit the program and launch options in Aurora’s desktop library.").into()));
            } else {
                entry.selected = !entry.selected;
                ui.ctx().request_repaint();
            }
        }
        y += pick_row_step;
        visible.push(id);
    }
    // A row activation and Y may arrive in one frame. Never import the
    // previous selection while the user is changing it or clearing search.
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let settled = picker_page_settled(bp, ui, f);
    let scope = picker_write_scope(bp, ui, f, &picker).filter(|_| {
        !transitioning && !selection_changed && !cleared && reveal.is_none()
            && !search && !open_search && !refresh && picker_uncontested(bp, f)
    });
    let selection = scope.map(|scope| (scope, ImportSelection {
        origin: picker.library_parent.as_ref().map(|parent| parent.ticket),
        revision: picker.revision,
        query: bp.library_query.clone(),
        selected: picker.selected().map(ImportSourceKey::of).collect(),
    }));
    let prior_y = picker.y_selection.take();
    let frame = ui.ctx().cumulative_frame_nr();
    // Explicit Y is still a picker-wide shortcut, not synthetic focus on the
    // Import button. It does not need that button's geometry, but it cannot
    // use a selection changed in this batch or ride an A/pointer activation.
    let y_current = selection.as_ref().is_some_and(|(scope, selection)| {
        prior_y.as_ref().is_some_and(|(old_frame, old_scope, old)| {
            old_frame.checked_add(1) == Some(frame) && old_scope == scope && old == selection
        })
    });
    let mut go = false;
    let mut button_a = false;
    if let Some((id, rect, hit, before)) = import_control {
        button_a = before && hit.activated;
        go = picker_visible_press(bp, ui, &mut picker.import_gesture,
            selection.clone().filter(|_| !f.y), rect, clip, &hit, before, settled);
        if !go && !f.y && scope.is_some() && button_a && bp.recording_fresh_a
            && !ui.input(picker_pointer_busy)
        {
            reveal_picker_control(bp, ui, id, rect, clip);
        }
    }
    let confirm = go || picker_accepts_y(f.y, y_current, settled, bp.focus.moved,
        button_a || bp.recording_fresh_a || ui.input(picker_pointer_busy));
    if settled && !bp.focus.moved {
        picker.y_selection = selection.map(|(scope, target)| (frame, scope, target));
    }
    if confirm && count == 0 {
        f.actions.push(Action::Toast(t!("Select at least one shortcut before importing.").into()));
    }
    if confirm && count > 0 {
        let imported = with_library(f.app, f.actions, |lib, ctx| {
            let owner = picker.owner;
            let first_new = active_shortcut_count(lib, ctx.state, owner)?;
            let fresh = lib.steam_shortcuts(ctx);
            let Some(picks) = picker.confirm(owner, &fresh) else {
                picker.review_again(fresh, &query);
                ctx.toast(t!("The shortcut list changed. Review it and select again."));
                return None;
            };
            // Import appends to the local list. Carry its actual key through
            // sorting; names can collide and a previous filter may hide it.
            let n = lib.import_shortcuts(picks);
            if n == 0 {
                picker.review_again(fresh, &query);
                ctx.toast(t!("The shortcut list changed. Review it and select again."));
                return None;
            }
            ctx.toast(t!("Imported {n} non-Steam games from Steam", n = n));
            lib.shortcut_rows(ctx).get(first_new).map(|row| Imported {
                owner: picker.owner, frame: ui.ctx().cumulative_frame_nr(), key: row.key,
            })
        }).flatten();
        bp.focus.pause_frame();
        bp.focus.current = None;
        bp.shortcut_picker = Some(picker);
        if let Some(result) = imported {
            // Explicit import keeps its pre-existing new-item handoff; it is
            // not a B/Cancel return to an unimported source.
            if let Some(picker) = bp.shortcut_picker.as_mut() {
                picker.library_parent = None;
            }
            close_picker(bp);
            bp.library_query.clear();
            ui.ctx().data_mut(|d| d.insert_temp(result_id(), result));
        }
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }

    if let Some(index) = reveal {
        let id = Id::unique(("bp-shortcut-pick", picker.owner, picker.revision, index));
        if bp.focus.exists(id) {
            bp.preferred = Some(id);
            bp.focus.current = Some(id);
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
            if let Some((rect, super::focus::Place::Page)) = bp.focus.focused() {
                let viewport = f.view.intersect(ui.clip_rect());
                let scroll = bp.scroller("page");
                let y = rect.top() - viewport.top() + scroll.pos;
                scroll.reveal(y, y + rect.height(), viewport.height(), 0.0);
            }
        } else {
            bp.focus.current = None;
        }
    } else if bp.library_search_open {
        bp.focus.current = None;
    } else {
        let jump = page_target(bp, f, 1, pick_row_step, visible.iter().copied());
        apply_page_target(bp, jump);
    }
    if visible.is_empty() {
        bp.preferred = Some(if bp.library_query.is_empty() { Id::unique(("bp-pick", "refresh")) } else { Id::unique("bp-lib-clear") });
        let title = if picker.entries.is_empty() { t!("Steam has no non-Steam games for this account.") } else { t!("No matching games") };
        empty(bp, ui, f, y, icons::CONTROLLER, title, "", None);
        y += 340.0 * s;
    }
    bp.shortcut_picker = Some(picker);
    y - top + 30.0 * s
}

fn accepts_input(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::handoff::focused(ui.ctx())
        && !bp.library_search_open && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
}

// Keep offscreen rows reachable without laying out their text.
fn shortcut_hit(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect, icon: &str, name: &str, status: &str) -> bool {
    if !ui.clip_rect().intersects(rect) {
        let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
        if f.is_steam_skin() && hit.focused {
            bp.focus.hide_ring();
        }
        return false;
    }
    let hit = if f.is_steam_skin() {
        zoo::zoo_action_row(ui, &mut bp.focus, id, rect, ui.clip_rect(), Some(icon), name, status, false, false, f.s)
    } else {
        compact_row(bp, ui, f, id, rect, icon, name, status)
    };
    hit.activated && accepts_input(bp, ui)
}

fn steam_shortcut_row_colors(
    focused: bool,
) -> (
    egui::Color32,
    egui::Color32,
    egui::Color32,
    egui::Color32,
    egui::Color32,
    egui::Color32,
) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_BG,
            SpPalette::GREYNEUTRAL_2,
            SpPalette::BLUE_8,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::GREYNEUTRAL_3,
            SpPalette::BLUE_8,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_11,
        )
    }
}

fn apply_shortcut_game_focus_ring(
    bp: &mut BigPicture,
    steam_skin: bool,
    focused: bool,
    rect: Rect,
    radius: f32,
) {
    if focused {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around(rect, radius);
        }
    }
}

fn shortcut_game_hit(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect, icon: &str,
    cover_url: Option<&str>, name: &str, status: &str,
) -> bool {
    let hit = shortcut_game_row(bp, ui, f, id, rect, icon, cover_url, name, status);
    ui.clip_rect().intersects(rect) && hit.activated && accepts_input(bp, ui)
}

/// Non-Steam shortcut row with optional local custom cover thumbnail and safe
/// icon fallback when the custom cover is unset or missing on disk.
fn shortcut_game_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    cover_url: Option<&str>,
    name: &str,
    status: &str,
) -> super::focus::Hit {
    if !ui.clip_rect().intersects(rect) {
        let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
        if f.is_steam_skin() && hit.focused {
            bp.focus.hide_ring();
        }
        return hit;
    }
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
    let p = ui.painter();
    let card_r = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 10.0 * s });
    let (fill, border, steam_thumb_bg, steam_thumb_icon, steam_name_ink, steam_status_ink) =
        steam_shortcut_row_colors(hit.focused);
    if steam_skin {
        if hit.focused {
            zoo::paint_button_focus_shadow(p, rect, s);
        }
        p.rect_filled(rect, card_r, fill);
        p.rect_stroke(rect, card_r, Stroke::new(1.0, border), StrokeKind::Inside);
    } else {
        p.rect_filled(rect, card_r, ui::widgets::mix(f.t.surface, f.t.surface_hover, hit.glow));
    }
    let thumb = Rect::from_center_size(pos2(rect.left() + 34.0 * s, rect.center().y), vec2(44.0 * s, 58.0 * s));
    let thumb_r = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 6.0 * s });
    let painted_cover = cover_url.is_some_and(|url| ui::widgets::paint_cover(ui, thumb, url, thumb_r));
    if !painted_cover {
        let (tf, ti) = if steam_skin {
            (steam_thumb_bg, steam_thumb_icon)
        } else {
            (f.t.raised, f.t.accent)
        };
        p.rect_filled(thumb, thumb_r, tf);
        p.text(thumb.center(), egui::Align2::CENTER_CENTER, icon, ui::widgets::font(22.0 * s), ti);
    }
    let text_x = thumb.right() + 18.0 * s;
    let value_width = if status.is_empty() { 0.0 } else { (rect.width() * 0.28).min(200.0 * s) };
    let (name_ink, status_ink) = if steam_skin {
        (steam_name_ink, steam_status_ink)
    } else {
        (f.t.text, f.t.text_dim)
    };
    paint::line(
        p,
        pos2(text_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        ui::widgets::font_semibold(21.0 * s),
        name_ink,
        (rect.right() - text_x - value_width - 16.0 * s).max(1.0),
    );
    if !status.is_empty() {
        paint::line(
            p,
            pos2(rect.right() - 16.0 * s, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            status,
            ui::widgets::font_medium(18.0 * s),
            status_ink,
            value_width,
        );
    }
    apply_shortcut_game_focus_ring(bp, steam_skin, hit.focused, rect, 10.0 * s);
    hit
}

/// Apply a user-selected or cleared custom cover path to an Aurora-managed
/// non-Steam shortcut without ever touching Steam's `shortcuts.vdf`.
fn apply_cover_update(
    lib: &mut crate::builtin::library::Library,
    key: Id,
    raw_path: Option<&str>,
) -> Result<Option<String>, &'static str> {
    lib.set_shortcut_cover(key, raw_path)
}

/// Display-only labels from the complete current-owner candidate set.
/// Each tuple is (raw title, importable lane, opaque existing stable key).
/// Reserve all literal titles (case-insensitively) before assigning any
/// ordinals, including literals such as "#1 · Hades". The input order is
/// not an identity: reordering/refiltering the same set yields the same
/// label for each existing key. No source paths, arguments or hashes shown.
pub(super) fn merged_shortcut_title_labels(rows: &[(&str, bool, u64)]) -> Vec<String> {
    use std::collections::HashSet;
    let mut labels: Vec<_> = rows.iter().map(|(title, _, _)| (*title).to_owned()).collect();
    let mut reserved: HashSet<_> = rows.iter().map(|(title, _, _)| title.to_lowercase()).collect();
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_by_cached_key(|&i| {
        let (title, importable, key)=rows[i];
        // Keep the existing local order within duplicate groups; added
        // and discoverable peers share the same ordinal namespace.
        (title.to_lowercase(), importable, title, key)
    });
    for group in order.chunk_by(|&a,&b|same_display_name(rows[a].0,rows[b].0)) {
        if group.len()<2 {continue;}
        let mut ordinal=1usize;
        for &i in group {
            loop {
                let candidate=format!("#{ordinal} · {}",rows[i].0);
                ordinal+=1;
                if reserved.insert(candidate.to_lowercase()) {
                    labels[i]=candidate;
                    break;
                }
            }
        }
    }
    labels
}

fn disambiguate_and_filter_rows_with_names(
    mut rows: Vec<crate::builtin::library::ShortcutRow>,
    raw: &str,
) -> Vec<(crate::builtin::library::ShortcutRow, String)> {
    rows.sort_by_cached_key(|g| (g.name.to_lowercase(), g.name.clone(), g.key.value()));
    let mut labels = vec![String::new(); rows.len()];
    let mut offset = 0;
    for group in rows.chunk_by(|a, b| same_display_name(&a.name, &b.name)) {
        if group.len() > 1 {
            for (i, row) in group.iter().enumerate() {
                labels[offset + i] = format!("#{} · {}", i + 1, row.name);
            }
        }
        offset += group.len();
    }
    // Match only against the real shortcut title, never the display-only "#1 · " ordinal.
    let order = super::search_rank::ranked_shortcut_indices(raw,
        rows.iter().enumerate().map(|(i, row)| (i, row.name.as_str(), "")));
    let mut by_index: Vec<_> = rows.into_iter().map(Some).collect();
    order.into_iter().map(|i| {
        let mut row = by_index[i].take().expect("rank returns unique row indices");
        let sort_name = row.name.clone();
        if !labels[i].is_empty() { row.name = std::mem::take(&mut labels[i]); }
        (row, sort_name)
    }).collect()
}

#[cfg(test)]
fn disambiguate_and_filter_rows(
    rows: Vec<crate::builtin::library::ShortcutRow>, raw: &str,
) -> Vec<crate::builtin::library::ShortcutRow> {
    disambiguate_and_filter_rows_with_names(rows, raw).into_iter().map(|(row,_)| row).collect()
}

pub(super) fn matching_rows(bp: &BigPicture, f: &mut Frame) -> (Vec<crate::builtin::library::ShortcutRow>, bool) {
    let (rows, no_games, _) = matching_rows_with_sort_names(bp, f);
    (rows, no_games)
}

pub(super) fn matching_rows_with_sort_names(bp: &BigPicture, f: &mut Frame)
    -> (Vec<crate::builtin::library::ShortcutRow>, bool, std::collections::HashMap<Id, String>)
{
    scoped_shortcut_rows_with_sort_names(f,&bp.library_query)
}

/// Same current-owner permission fence, but retain all raw titles for the
/// native merged Non-Steam projection before its own query/rank/scope.
pub(super) fn native_full_shortcut_rows_with_sort_names(f: &mut Frame)
    -> (Vec<crate::builtin::library::ShortcutRow>, bool, std::collections::HashMap<Id, String>)
{
    let mut rows=current_owner_shortcut_rows(f);
    rows.sort_by_cached_key(|g|(g.name.to_lowercase(),g.name.clone(),g.key.value()));
    let names=rows.iter().map(|row|(row.key,row.name.clone())).collect();
    let no_games=rows.is_empty();
    (rows,no_games,names)
}

fn current_owner_shortcut_rows(f:&mut Frame)->Vec<crate::builtin::library::ShortcutRow> {
    let Some(owner) = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo) else {
        return Vec::new();
    };
    // A cached/offline viewer alone does not identify the library's active
    // owner while its account-switch event is in flight.
    with_library(f.app, f.actions, |lib, ctx|
        active_shortcut_count(lib, ctx.state, owner).map(|_| lib.shortcut_rows(ctx))).flatten().unwrap_or_default()
}

fn scoped_shortcut_rows_with_sort_names(f: &mut Frame, raw:&str)
    -> (Vec<crate::builtin::library::ShortcutRow>, bool, std::collections::HashMap<Id, String>)
{
    let rows=current_owner_shortcut_rows(f);
    let no_games = rows.is_empty();
    let mut sort_names = std::collections::HashMap::new();
    let rows = disambiguate_and_filter_rows_with_names(rows, raw).into_iter().map(|(row, name)| {
        sort_names.insert(row.key, name);
        row
    }).collect();
    (rows, no_games, sort_names)
}

/// Native shortcut pages live on the normal Page stack, never under a fake
/// Steam AppId. The opaque visit token binds the actual owner + Library key.
pub(super) const DETAIL_ROUTE: &str = "bp-shortcut-detail";

#[derive(Clone, PartialEq, Eq)]
struct ShortcutVisit {
    owner: u64,
    key: Id,
    nonce: u64,
    login: u64,
    launch_epoch: u64,
}

impl ShortcutVisit {
    fn current(&self, f: &Frame) -> bool {
        !f.app.demo && super::identity::viewer(&f.app.state) == Some(self.owner)
            && f.app.qam_identity_epochs().0 == self.login
            && f.app.state.launch_epoch == self.launch_epoch
    }

    fn route(&self, stage: &str) -> Page {
        Page::Embedded(DETAIL_ROUTE.into(), Some(format!("{}:{:016x}:{}:{stage}", self.owner, self.key.value(), self.nonce)))
    }
    fn detail_control(&self, stage: &str, action: &str) -> Id {
        Id::unique(("bp-shortcut-detail-control", self.owner, self.key, self.login, self.nonce, stage, action))
    }
    fn detail_stop_control(&self, launch_id: u64) -> Id {
        Id::unique(("bp-shortcut-detail-stop", self.owner, self.key, self.login, self.nonce, launch_id))
    }
    fn property_control(&self, slot: usize) -> Id {
        Id::unique(("shortcut-property-field", self.owner, self.key, self.nonce, slot))
    }
    fn stage(&self, arg: Option<&str>) -> Option<&'static str> {
        ["detail", "manage", "properties"].into_iter().find(|stage|
            matches!(self.route(stage), Page::Embedded(_, Some(token)) if Some(token.as_str()) == arg))
    }
}

#[derive(Clone)]
struct ShortcutCoverParent {
    ctx: egui::Context,
    visit: ShortcutVisit,
    page_epoch: u64,
    scroll_pos: f32,
    scroll_target: f32,
}

impl ShortcutCoverParent {
    fn is_current(&self, bp: &BigPicture) -> bool {
        bp.active && bp.page_focus_epoch == self.page_epoch && bp.page() == self.visit.route("manage")
    }
}

fn shortcut_cover_return_key(ctx: &egui::Context) -> Id {
    Id::unique(("shortcut-cover-return", ctx.viewport_id()))
}

fn shortcut_cover_returned_this_frame(ctx: &egui::Context) -> bool {
    let id = shortcut_cover_return_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<u64>(id)) == Some(frame)
}

// A Decky refresh may keep the key while replacing the launch projection.
// A visit never adopts a new target from such a refresh. A fresh selection
// (or a verified local Properties save) is the only way to bind a target.
#[derive(Clone)]
struct BoundShortcutVisit<T> {
    visit: ShortcutVisit,
    target: Option<T>,
}

impl<T: PartialEq> BoundShortcutVisit<T> {
    fn observe(&mut self, sampled: Option<&T>, active_pass: bool) -> bool {
        let same = self.target.as_ref().is_some_and(|target| Some(target) == sampled);
        if !same && active_pass {
            self.target = None;
        }
        same
    }
}

type LiveShortcutVisit = BoundShortcutVisit<crate::builtin::library::ResolvedShortcutLaunch>;

fn shortcut_visit_id() -> Id { Id::unique("bp-shortcut-detail-visit") }

// A painted action is not authority on its own. Bind the previous full
// registration to the exact visit, authenticated login, and resolved target,
// rather than to a row index, cover position, or merely the control name.
#[derive(Clone, PartialEq)]
struct ShortcutActionStamp<T> {
    visit: ShortcutVisit,
    page_epoch: u64,
    stage: &'static str,
    action: &'static str,
    control: Id,
    online: bool,
    target: T,
    name: String,
    cover: Option<String>,
    rect: Rect,
    clip: Rect,
}

#[derive(Clone)]
struct ShortcutActionHistory<T> {
    stamp: ShortcutActionStamp<T>,
    frame: u64,
    focused: bool,
    down: Option<super::RecordingContactDown>,
}

impl<T: PartialEq> ShortcutActionHistory<T> {
    fn continues(&self, stamp: &ShortcutActionStamp<T>, frame: u64) -> bool {
        self.frame.checked_add(1) == Some(frame) && &self.stamp == stamp
            && super::recording_full_rect(stamp.rect, stamp.clip)
    }

    fn permits(&self, stamp: &ShortcutActionStamp<T>, frame: u64, activated: bool,
        fresh_a: bool, contact_release: bool, primary_click: bool) -> bool {
        activated && self.continues(stamp, frame)
            && ((!primary_click && fresh_a && self.focused)
                || (!fresh_a && contact_release && primary_click))
    }
}

#[cfg(test)]
mod w27_shortcut_action_tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    fn stamp(scale: f32, action: &'static str) -> ShortcutActionStamp<&'static str> {
        let key = Id::new("fixture-shortcut");
        ShortcutActionStamp {
            visit: ShortcutVisit { owner: 7, key, nonce: 22, login: 3, launch_epoch: 4 },
            page_epoch: 9, stage: if action == "clear" { "manage" } else { "detail" },
            action, control: key.with(action), online: true, target: "synthetic-target",
            name: "Synthetic".into(), cover: Some("fixture-cover".into()),
            rect: shortcut_button_hit_rect(pos2(30.0, 40.0), 128.0 * scale, scale, true),
            clip: Rect::from_min_max(pos2(0.0, 0.0), pos2(480.0, 400.0)),
        }
    }

    #[test]
    fn shortcut_visit_rejects_same_key_source_replacement_until_reopened() {
        let shown = stamp(1.0, "play").visit;
        let original = ("program-a", "initial options");
        let replacement = ("program-a", "refreshed options");
        let mut bound = BoundShortcutVisit { visit: shown.clone(), target: Some(original) };

        assert!(bound.observe(Some(&original), true));
        assert!(!bound.observe(Some(&replacement), true));
        assert!(!bound.observe(Some(&replacement), true));
        assert!(!bound.observe(Some(&original), true));
        assert_eq!(bound.visit.route("detail"), shown.route("detail"));

        let new_visit = ShortcutVisit { nonce: shown.nonce + 1, ..shown.clone() };
        let mut reopened = BoundShortcutVisit { visit: new_visit, target: Some(replacement) };
        assert!(reopened.observe(Some(&replacement), true));
        assert_ne!(reopened.visit.detail_control("detail", "play"), shown.detail_control("detail", "play"));
    }

    #[test]
    fn shortcut_visit_retires_only_on_its_active_pass_and_never_revives_after_removal() {
        let mut bound = BoundShortcutVisit {
            visit: stamp(1.0, "manage").visit,
            target: Some("fixture-target"),
        };

        assert!(!bound.observe(None, false)); // discarded or outgoing draw
        assert!(bound.observe(Some(&"fixture-target"), true));
        assert!(!bound.observe(None, true)); // removal in the live detail
        assert!(!bound.observe(Some(&"fixture-target"), true));
        assert!(!bound.observe(None, true)); // absent is never a matched target
    }

    #[test]
    fn shortcut_scroll_gate_keeps_raw_and_consumed_wheel_and_active_gesture() {
        let wheel = |delta, phase| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta, phase,
            source: egui::MouseWheelSource::Trackpad, modifiers: Modifiers::NONE,
        };
        let mut input = egui::InputState::default();
        assert!(!shortcut_manual_scroll(0.0, &input));
        assert!(shortcut_manual_scroll(0.1, &input));
        input.smooth_scroll_delta = vec2(0.0, 0.25);
        assert!(shortcut_manual_scroll(0.0, &input));
        assert_eq!(input.smooth_scroll_delta, vec2(0.0, 0.25));
        input.smooth_scroll_delta = egui::Vec2::ZERO;
        input.raw.events.push(wheel(vec2(0.0, 8.0), TouchPhase::Move));
        assert!(shortcut_manual_scroll(0.0, &input));
        input.raw.events[0] = wheel(vec2(-8.0, 0.0), TouchPhase::Move);
        assert!(shortcut_manual_scroll(0.0, &input));
        assert_eq!(input.raw.events.len(), 1);
        input.raw.events[0] = wheel(vec2(0.0, 8.0), TouchPhase::Cancel);
        assert!(!shortcut_manual_scroll(0.0, &input));

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (time, events, expected) in [
            (1.0, vec![wheel(egui::Vec2::ZERO, TouchPhase::Start)], true),
            (1.02, vec![wheel(vec2(0.0, 4.0), TouchPhase::Move)], true),
            (1.04, vec![], true), // resting finger: no new delta or wheel event
            (1.06, vec![wheel(egui::Vec2::ZERO, TouchPhase::End)], false),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), events, ..Default::default() }, |ui| {
                // A nested scroll consumer can already have taken this delta.
                ui.ctx().input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
                assert_eq!(ui.input(|i| shortcut_manual_scroll(0.0, i)), expected);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w27_shortcut_offscreen_a_reveals_then_only_stable_new_a_acts() {
        for scale in [1.0, 1.15, 1.42, 1.5] {
            for action in ["play", "clear"] {
                let shown = stamp(scale, action);
                let mut clipped = shown.clone();
                clipped.clip.min.y = clipped.rect.top() + 1.0;
                let hidden = ShortcutActionHistory { stamp: clipped.clone(), frame: 5, focused: true, down: None };
                assert!(!hidden.permits(&clipped, 6, true, true, false, false));
                // The generic Focus painter deliberately accepts an offscreen
                // A. This history cannot authorize an offscreen or first-shown hit.
                assert!(!hidden.permits(&shown, 6, true, true, false, false));
                let visible = ShortcutActionHistory { stamp: shown.clone(), frame: 6, focused: true, down: None };
                assert!(!visible.permits(&shown, 7, true, false, false, false), "held/repeated A");
                assert!(visible.permits(&shown, 7, true, true, false, false));
                let consumed = ShortcutActionHistory { frame: 7, ..visible.clone() };
                assert!(!consumed.permits(&shown, 7, true, true, false, false), "same-frame duplicate");
                assert!(!consumed.permits(&shown, 9, true, true, false, false), "missing frame");
                let unfocused = ShortcutActionHistory { focused: false, ..visible.clone() };
                assert!(!unfocused.permits(&shown, 7, true, true, false, false));
                let mut moved = shown.clone();
                moved.rect = moved.rect.translate(vec2(0.0, 20.0));
                assert!(!visible.permits(&moved, 7, true, true, false, false), "scroll in progress");
            }
        }
    }

    #[test]
    fn w27_shortcut_actual_focus_hit_cannot_turn_offscreen_a_into_action() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let original = stamp(1.42, "play");
        bp.focus.current = Some(original.control);
        let screen = original.clip;
        let mut clipped = original.clone();
        clipped.clip.min.y = clipped.rect.bottom() + 2.0;
        // Exercise the actual Focus and production witness consumer, with no
        // library, game, cover, or external side effect behind the callback.
        for (current, press, fresh, settled, expected) in [
            (clipped, true, true, false, false),
            (original.clone(), true, false, true, false), // stale held key
            (original.clone(), false, false, true, false),
            (original.clone(), true, true, true, true),
            (original.clone(), false, false, true, false),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.recording_fresh_a = fresh;
                bp.focus.begin(ui, None, press);
                let before = bp.focus.controller_press_on(current.control);
                let hit = bp.focus.item(ui, current.control, current.rect, current.clip, super::super::focus::Place::Page);
                if press { assert!(hit.activated, "Focus accepts the A edge even offscreen"); }
                assert_eq!(visible_shortcut_action(&mut bp, ui, current.clone(), &hit, before, settled, true), expected);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w27_shortcut_changed_visit_login_target_and_control_reject_old_evidence() {
        let original = stamp(1.42, "clear");
        let stable = ShortcutActionHistory { stamp: original.clone(), frame: 8, focused: true, down: None };
        assert!(stable.permits(&original, 9, true, true, false, false));
        let changes: [fn(&mut ShortcutActionStamp<&'static str>); 10] = [
            |s| s.visit.owner += 1, |s| s.visit.key = Id::new("other-shortcut"),
            |s| s.visit.nonce += 1, |s| s.visit.login += 1,
            |s| s.visit.launch_epoch += 1, |s| s.page_epoch += 1,
            |s| s.target = "replacement-target", |s| s.cover = Some("replacement-cover".into()),
            |s| s.online = false, |s| s.control = Id::new("another-control"),
        ];
        for change in changes {
            let mut other = original.clone();
            change(&mut other);
            assert!(!stable.permits(&other, 9, true, true, false, false));
            assert!(!stable.permits(&other, 9, true, false, true, true));
        }
        assert!(!stable.permits(&stamp(1.42, "play"), 9, true, true, false, false));
    }

    #[test]
    fn w27_shortcut_touch_same_contact_requires_full_stable_control_and_real_click() {
        let original = stamp(1.42, "play");
        let at = original.rect.center();
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let start = touch(1, TouchPhase::Start, at);
        let end = touch(1, TouchPhase::End, at);
        let (down, first) = super::super::recording_contact_edges(&[start.clone()], original.rect, None, true);
        assert!(down.is_some() && !first);
        let history = ShortcutActionHistory { stamp: original.clone(), frame: 10, focused: false, down };
        let (_, released) = super::super::recording_contact_edges(&[end.clone()], original.rect, history.down, true);
        assert!(released && history.permits(&original, 11, true, false, released, true));
        assert!(!history.permits(&original, 11, true, false, released, false), "no actual click");
        assert!(!history.permits(&original, 11, true, true, released, true), "mixed pad+touch");
        assert!(!super::super::recording_contact_edges(&[end.clone()], original.rect, None, true).1);
        // Direct stationary contact is not a wheel gesture. Keep its original
        // down witness across an idle frame; a moving/retired row cannot
        // reattach a delayed release without a fresh contact.
        let mut input = egui::InputState::default();
        input.raw.events.push(touch(1, TouchPhase::Move, at));
        assert!(!shortcut_manual_scroll(0.0, &input));
        let (held, released) = super::super::recording_contact_edges(&[], original.rect, history.down, true);
        assert!(held.is_some() && !released);
        let idle = ShortcutActionHistory { frame: 11, down: held, ..history.clone() };
        let (_, released) = super::super::recording_contact_edges(&[end.clone()], original.rect, idle.down, true);
        assert!(released && idle.permits(&original, 12, true, false, released, true));
        let (_, retired) = super::super::recording_contact_edges(&[end.clone()], original.rect, idle.down, false);
        assert!(!retired && !idle.permits(&original, 12, true, false, retired, true));
        let alien = touch(2, TouchPhase::End, at);
        assert!(!super::super::recording_contact_edges(&[alien], original.rect, history.down, true).1);
        let outside = pos2(original.rect.right() + 20.0, at.y);
        let drag = touch(1, TouchPhase::Move, outside);
        assert!(!super::super::recording_contact_edges(&[drag, end.clone()], original.rect, history.down, true).1);
        assert!(!super::super::recording_contact_edges(&[end], original.rect, history.down, false).1);
        // A normal synthetic primary mouse down/up is also the same control.
        let pointer = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let (down, _) = super::super::recording_contact_edges(&[pointer(true)], original.rect, None, true);
        assert!(super::super::recording_contact_edges(&[pointer(false)], original.rect, down, true).1);
    }
}

type ShortcutLiveStampTarget = (
    ResolvedShortcutLaunch,
    Option<ShortcutPropertyDraft>,
    Option<u64>,
);
type ShortcutLiveStamp = ShortcutActionStamp<ShortcutLiveStampTarget>;

// The per-action cache is temporary only, never authority for another visit.

fn shortcut_action_cache(ui: &Ui, action: &'static str) -> Id {
    Id::unique(("bp-shortcut-visible-action", ui.ctx().viewport_id(), action))
}

// Match screens::button's real registration, not its taller layout slot.
// sp_button expands tiny hit targets around the centered Steam button.
fn shortcut_button_hit_rect(at: egui::Pos2, width: f32, scale: f32, steam: bool) -> Rect {
    let slot_h = 72.0 * scale;
    if !steam {
        return Rect::from_min_size(at, vec2(width, slot_h));
    }
    let min = paint::MIN_HIT_TARGET_PX;
    let h = (50.0 * scale).max(min).min(slot_h);
    let r = Rect::from_min_size(pos2(at.x, at.y + (slot_h - h) * 0.5), vec2(width, h));
    Rect::from_center_size(r.center(), vec2(r.width().max(min), r.height().max(min)))
}

// egui 0.37 has no raw_scroll_delta. ScrollArea may consume the current
// smoothed delta, while a trackpad gesture can still be active in an empty
// frame. Preserve all three signals without consuming input or mistaking a
// direct touchscreen contact for wheel motion (the action witness owns that).
fn shortcut_manual_scroll(stick: f32, input: &egui::InputState) -> bool {
    stick != 0.0 || input.smooth_scroll_delta != egui::Vec2::ZERO || input.is_scrolling()
        || input.raw.events.iter().any(|event| matches!(event,
            egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, .. }
            if *delta != egui::Vec2::ZERO))
}

fn shortcut_action_scope_open(bp: &BigPicture, ui: &Ui, f: &Frame,
    visit: &ShortcutVisit, stage: &str) -> bool {
    detail_input_allowed(bp, ui, f) && visit.current(f) && bp.page() == visit.route(stage)
        // Closing the picker owns its input frame; do not replay an adjacent
        // activation on the newly restored Manage controls.
        && !shortcut_cover_returned_this_frame(ui.ctx())
        && bp.shortcut_picker.is_none() && bp.game_gear_menu.is_none()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard()
}

// Consume only an actual controller edge or the same real primary contact;
// the generic Focus::item intentionally permits offscreen A for navigation.
fn visible_shortcut_action<T: Clone + PartialEq + Send + Sync + 'static>(
    bp: &mut BigPicture, ui: &Ui, stamp: ShortcutActionStamp<T>,
    hit: &super::focus::Hit, controller_before: bool, settled: bool, live: bool) -> bool {
    let cache = shortcut_action_cache(ui, stamp.action);
    let frame = ui.ctx().cumulative_frame_nr();
    let shown = live && settled && super::recording_full_rect(stamp.rect, stamp.clip)
        && hit.response.as_ref().is_some_and(|r| r.enabled()
            && r.rect == stamp.rect && r.interact_rect == stamp.rect);
    let previous = ui.ctx().data(|d| d.get_temp::<ShortcutActionHistory<T>>(cache));
    let continuous = shown && previous.as_ref().is_some_and(|last| last.continues(&stamp, frame));
    let (fresh_a, contact, released, pointer_busy, raw_a) = ui.input(|i| {
        let pointer_busy = i.pointer.primary_down() || i.pointer.primary_pressed()
            || i.pointer.primary_released() || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let repeat = i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. }));
        let fresh = controller_before && bp.recording_fresh_a && !pointer_busy && !repeat
            && !bp.focus.moved && bp.focus.last_dir.is_none() && hit.focused;
        let (down, release) = super::recording_contact_edges(&i.events, stamp.rect,
            previous.as_ref().filter(|_| continuous).and_then(|p| p.down), continuous);
        (fresh, down, release, pointer_busy, bp.recording_fresh_a)
    });
    let primary_click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let permitted = continuous && previous.as_ref().is_some_and(|last| last.permits(
        &stamp, frame, hit.activated, fresh_a, released && !raw_a && !controller_before, primary_click));
    // Retire partial, moving, covered or replaced targets. A press from the
    // previous scope cannot reattach merely because a release arrives here.
    ui.ctx().data_mut(|d| {
        if shown {
            d.insert_temp(cache, ShortcutActionHistory { stamp: stamp.clone(), frame,
                focused: hit.focused, down: contact.filter(|_| !raw_a && !controller_before) });
        } else {
            d.remove::<ShortcutActionHistory<T>>(cache);
        }
    });
    if hit.activated && !permitted && controller_before && !pointer_busy && live {
        bp.focus.current = Some(stamp.control);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        let scroll = bp.scroller("page");
        if stamp.clip.is_positive() && stamp.rect.is_positive() {
            let y = stamp.rect.top() - stamp.clip.top() + scroll.pos;
            scroll.reveal(y, y + stamp.rect.height(), stamp.clip.height(), 0.0);
        }
        ui.ctx().request_repaint();
    }
    permitted
}

fn unique_shortcut_row(
    rows: Vec<crate::builtin::library::ShortcutRow>,
    key: Id,
) -> Option<crate::builtin::library::ShortcutRow> {
    let mut matches = rows.into_iter().filter(|row| row.key == key);
    let row = matches.next()?;
    matches.next().is_none().then_some(row)
}

#[test]
fn shortcut_detail_key_survives_reorder_and_rejects_duplicate_or_removed() {
    let key = Id::new("fixture-a");
    let make = |key| crate::builtin::library::ShortcutRow {
        key, name: "synthetic".into(), running: false, custom_cover: None,
    };
    let other = Id::new("fixture-b");
    assert_eq!(unique_shortcut_row(vec![make(other), make(key)], key).unwrap().key, key);
    assert_eq!(unique_shortcut_row(vec![make(key), make(other)], key).unwrap().key, key);
    assert!(unique_shortcut_row(vec![make(key), make(key)], key).is_none());
    assert!(unique_shortcut_row(vec![make(other)], key).is_none());
}

type ShortcutDetailSample = (
    crate::builtin::library::ShortcutRow,
    crate::builtin::library::ResolvedShortcutLaunch,
    Option<u64>, // exact failed read of this row's saved choice, never derived from URI absence
);

fn scoped_detail(f: &mut Frame, owner: u64, key: Id) -> Option<ShortcutDetailSample> {
    if f.app.demo || owner == 0 || super::identity::viewer(&f.app.state) != Some(owner) { return None; }
    with_library(f.app, f.actions, |lib, ctx| {
        active_shortcut_count(lib, ctx.state, owner)?;
        let (rows, failure) = lib.shortcut_rows_for_detail(ctx, key);
        let row = unique_shortcut_row(rows, key)?;
        let target = lib.resolve_shortcut_launch_by_key(key)?;
        (target.key == row.key).then_some((row, target, failure))
    }).flatten()
}

/// Exactly one real local playback and one unique running library row may
/// establish this card. Names, profile AppIds and PIDs are not identities.
fn running_shortcut_row(
    serial: u64, running_serials: &[u64], rows: Vec<crate::builtin::library::ShortcutRow>,
) -> Option<crate::builtin::library::ShortcutRow> {
    if serial == 0 || running_serials != [serial] { return None; }
    let mut running = rows.iter().filter(|row| row.running);
    let key = running.next()?.key;
    if running.next().is_some() { return None; }
    unique_shortcut_row(rows, key).filter(|row| row.running)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn running_menu_playback(bp: &BigPicture, f: &Frame) -> Option<(u64, u64, u64)> {
    if !bp.active || f.app.demo || f.app.state.playing.is_some() { return None; }
    let owner = super::identity::viewer(&f.app.state)?;
    if owner == 0 || bp.shortcut_snapshot_owner != Some(owner) { return None; }
    let super::Playback::Shortcut { serial, .. } = &bp.playback else { return None; };
    if *serial == 0 { return None; }
    Some((owner, f.app.qam_identity_epochs().0, *serial))
}

pub(super) fn running_menu_shortcut(bp: &BigPicture, f: &mut Frame)
    -> Option<super::steam_ui::main_menu::MainMenuRunningShortcut>
{
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use super::steam_ui::main_menu::{MainMenuRunningShortcut, ShortcutRunningIdentity};
        let (owner, login, serial) = running_menu_playback(bp, f)?;
        let in_game = bp.in_game();
        // Bracket two independent row reads with the actual running-instance
        // snapshot; never consume the launch/exit event or derive a key from PID.
        let (row, can_details) = with_library(f.app, f.actions, |lib, ctx| {
            active_shortcut_count(lib, ctx.state, owner)?;
            let first_serials: Vec<_> = lib.running_shortcuts().into_iter().map(|item| item.launch_id).collect();
            let first = running_shortcut_row(serial, &first_serials, lib.shortcut_rows(ctx))?;
            let second_rows = lib.shortcut_rows(ctx);
            let second_serials: Vec<_> = lib.running_shortcuts().into_iter().map(|item| item.launch_id).collect();
            let second = running_shortcut_row(serial, &second_serials, second_rows)?;
            if first.key != second.key || active_shortcut_count(lib, ctx.state, owner).is_none() {
                return None;
            }
            let can_details = !in_game && lib.resolve_shortcut_launch_by_key(second.key)
                .is_some_and(|target| target.key == second.key);
            Some((second, can_details))
        }).flatten()?;
        if running_menu_playback(bp, f) != Some((owner, login, serial))
            || bp.in_game() != in_game || (!in_game && !can_details)
        { return None; }
        Some(MainMenuRunningShortcut {
            identity: ShortcutRunningIdentity { owner, login, serial, key: row.key },
            name: row.name,
            in_game,
            details_available: can_details,
        })
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (bp, f);
        None
    }
}

#[test]
fn w30_running_shortcut_rejects_ambiguous_and_stale_instances() {
    let a = Id::new("first-local-row");
    let b = Id::new("second-local-row");
    let row = |key, running| crate::builtin::library::ShortcutRow {
        key, name: "same synthetic name".into(), running, custom_cover: None,
    };
    assert_eq!(running_shortcut_row(7, &[7], vec![row(a, false), row(b, true)]).unwrap().key, b);
    assert!(running_shortcut_row(7, &[7, 8], vec![row(a, true)]).is_none());
    assert!(running_shortcut_row(7, &[8], vec![row(a, true)]).is_none());
    assert!(running_shortcut_row(7, &[7], vec![row(a, true), row(b, true)]).is_none());
    assert!(running_shortcut_row(7, &[7], vec![row(a, true), row(a, false)]).is_none());
    assert!(running_shortcut_row(7, &[7], vec![row(a, false)]).is_none());
    assert!(running_shortcut_row(0, &[0], vec![row(a, true)]).is_none());
}

pub(super) fn scoped_shortcut_row(f: &mut Frame, owner: u64, key: Id)
    -> Option<crate::builtin::library::ShortcutRow>
{
    scoped_detail(f, owner, key).map(|(row, _, _)| row)
}

fn detail_input_allowed(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    bp.active && !bp.in_game() && !f.app.demo && accepts_input(bp, ui)
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.osk_open()
        && bp.library_filter_drawer.is_none()
}

fn shortcut_detail_active_pass(bp: &BigPicture, ui: &Ui, arg: Option<&str>) -> bool {
    bp.active && matches!(bp.page(), Page::Embedded(route, token)
        if route == DETAIL_ROUTE && token.as_deref() == arg)
        && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard()
}

fn sample_shortcut_visit(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, arg: Option<&str>,
) -> Option<(ShortcutVisit, &'static str, ShortcutDetailSample)> {
    let mut bound = ui.ctx().data(|d| d.get_temp::<LiveShortcutVisit>(shortcut_visit_id()))?;
    // Outgoing/pass-through frames for another route cannot retire this visit.
    let stage = bound.visit.stage(arg)?;
    let current_account = bound.visit.current(f);
    let had_target = bound.target.is_some();
    let sample = if had_target && current_account {
        scoped_detail(f, bound.visit.owner, bound.visit.key)
    } else {
        None
    };
    let front = shortcut_detail_active_pass(bp, ui, arg);
    if !bound.observe(sample.as_ref().map(|(_, target, _)| target), front) {
        if front && had_target {
            if stage == "properties" {
                discard_shortcut_properties(bp, ui.ctx());
            } else {
                retire_property_ime(ui.ctx());
            }
            let owns_picker = bp.shortcut_picker.as_ref().is_some_and(|picker| {
                picker.owner == bound.visit.owner && picker.cover_browser.as_ref()
                    .is_some_and(|browser| browser.target_key == bound.visit.key)
            });
            if owns_picker && current_account {
                close_picker(bp);
            } else if owns_picker {
                bp.shortcut_picker = None;
                bp.library_query.clear();
                bp.library_search_open = false;
            }
            ui.ctx().data_mut(|d| {
                d.remove::<ShortcutPropertiesEditor>(shortcut_properties_editor_id());
                d.insert_temp(shortcut_visit_id(), bound);
            });
            *bp.scroller("page") = Default::default();
            bp.focus.current = None;
            bp.focus.pause_frame();
            ui.ctx().request_repaint();
        }
        return None;
    }
    Some((bound.visit, stage, sample?))
}

pub(super) fn open_shortcut_detail(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, owner: u64, key: Id) -> bool {
    if !detail_input_allowed(bp, ui, f) { return false; }
    let Some((_, target, _)) = scoped_detail(f, owner, key) else { return false; };
    let visit = ShortcutVisit { owner, key, nonce: ui.ctx().cumulative_frame_nr(),
        login: f.app.qam_identity_epochs().0, launch_epoch: f.app.state.launch_epoch };
    let page = visit.route("detail");
    ui.ctx().data_mut(|d| d.insert_temp(shortcut_visit_id(), BoundShortcutVisit { visit, target: Some(target) }));
    bp.focus.current = Some(key);
    bp.open(page, f.now);
    true
}

// A Properties route never learns a new record from drawing the page. Only a
// witnessed Manage action or a verified local Save issues a new origin.
#[derive(Clone)]
struct ShortcutPropertyOrigin<T> {
    visit: ShortcutVisit,
    page_epoch: u64,
    expected: std::sync::Arc<T>,
}

impl<T: PartialEq> ShortcutPropertyOrigin<T> {
    fn accepts(&self, visit: &ShortcutVisit, page_epoch: u64, fresh: Option<&T>) -> bool {
        &self.visit == visit && self.page_epoch == page_epoch
            && fresh == Some(self.expected.as_ref())
    }

    fn observe(origin: &mut Option<Self>, visit: &ShortcutVisit, page_epoch: u64,
        fresh: Option<&T>, front: bool) -> Option<std::sync::Arc<T>> {
        let verified = origin.as_ref().filter(|origin| origin.accepts(visit, page_epoch, fresh))
            .map(|origin| origin.expected.clone());
        if front && verified.is_none() { *origin = None; }
        verified
    }
}

type LiveShortcutPropertyOrigin = ShortcutPropertyOrigin<ShortcutPropertyDraft>;
const REOPEN_SHORTCUT_PROPERTIES: &str = "Shortcut changed. Reopen Properties.";

fn shortcut_property_origin_id() -> Id { Id::unique("bp-shortcut-property-origin") }

fn read_shortcut_property_source(f: &mut Frame, visit: &ShortcutVisit) -> Option<ShortcutPropertyDraft> {
    if !visit.current(f) { return None; }
    with_library(f.app, f.actions, |lib, ctx| {
        active_shortcut_count(lib, ctx.state, visit.owner)?;
        lib.shortcut_property_draft(visit.owner, visit.key)
    }).flatten()
}

fn arm_shortcut_properties(bp: &mut BigPicture, ctx: &egui::Context,
    visit: ShortcutVisit, expected: Option<ShortcutPropertyDraft>) {
    discard_shortcut_properties(bp, ctx);
    if let Some(expected) = expected {
        let origin = LiveShortcutPropertyOrigin {
            visit, page_epoch: bp.page_focus_epoch, expected: std::sync::Arc::new(expected),
        };
        ctx.data_mut(|d| d.insert_temp(shortcut_property_origin_id(), origin));
    }
}

fn discard_shortcut_properties(bp: &mut BigPicture, ctx: &egui::Context) {
    let owns_osk = !bp.osk_open() && ctx.data(|d| {
        d.get_temp::<ShortcutPropertiesEditor>(shortcut_properties_editor_id())
            .is_some_and(|editor| editor.keyboard.is_some())
    });
    forget_shortcut_property_input(ctx);
    ctx.data_mut(|d| {
        d.remove::<LiveShortcutPropertyOrigin>(shortcut_property_origin_id());
        d.remove::<ShortcutPropertiesEditor>(shortcut_properties_editor_id());
    });
    if owns_osk {
        bp.osk.discard_presses();
        bp.osk.reset_focus();
    }
}

fn forget_shortcut_property_input(ctx: &egui::Context) {
    retire_property_ime(ctx);
    let key = keyboard_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<PropertyKeyboard>(key);
        d.remove::<Option<FieldInput>>(key.with("input"));
    });
}

#[derive(Clone)]
struct ShortcutPropertiesEditor {
    visit: ShortcutVisit,
    page_epoch: u64,
    expected: std::sync::Arc<ShortcutPropertyDraft>,
    values: ShortcutPropertyValues,
    keyboard: Option<usize>,
    keyboard_started: u64,
    limit_rejected: bool,
    field_error: Option<ShortcutPropertyField>,
    compatible: ShortcutRuntimeRows,
    runtime: ShortcutRuntimeRead,
}

fn shortcut_properties_editor_id() -> Id { Id::unique("bp-shortcut-property-editor") }

// This keyboard is painted inside the properties page. Routing it through
// split_osk_field would disable its own page and draw a second keyboard.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PropertyKeyboard {
    visit: ShortcutVisit,
    epoch: u64,
    slot: usize,
    opened: u64,
}

impl PropertyKeyboard {
    fn matches(&self, page: &Page, epoch: u64, owner: Option<u64>, login: u64, launch: u64) -> bool {
        self.slot < 4 && self.epoch == epoch && owner == Some(self.visit.owner)
            && self.visit.login == login && self.visit.launch_epoch == launch
            && *page == self.visit.route("properties")
    }
}

fn keyboard_key(ctx: &egui::Context) -> Id {
    shortcut_properties_editor_id().with(ctx.viewport_id())
}

pub(super) fn property_keyboard(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context)
    -> Option<PropertyKeyboard>
{
    let key = keyboard_key(ctx);
    let owner = ctx.data(|d| d.get_temp::<PropertyKeyboard>(key));
    if bp.active && !bp.in_game() && !app.demo && !app.exiting
        && matches!(bp.stack.last(), Some(Page::Embedded(route, _)) if route == DETAIL_ROUTE)
        && let Some(owner) = owner.as_ref()
        && owner.matches(&bp.page(), bp.page_focus_epoch, super::identity::viewer(&app.state),
            app.qam_identity_epochs().0, app.state.launch_epoch) {
        return Some(owner.clone());
    }
    if ctx.current_pass_index() == 0 && !ctx.will_discard() {
        if owner.is_some() {
            retire_property_ime(ctx);
            ctx.data_mut(|d| {
                d.remove::<PropertyKeyboard>(key);
                d.remove::<Option<FieldInput>>(key.with("input"));
            });
        }
        fence_retired_property_ime(ctx);
    }
    None
}

// Only ownership/IME booleans survive a local property field. Native preedit
// text is never retained, displayed elsewhere or added to learned history.
#[derive(Clone, Default)]
struct PropertyImeScope {
    owner: Option<PropertyKeyboard>,
    composing: bool,
    retired: bool,
    frame: Option<u64>,
}

fn property_ime_key(ctx: &egui::Context) -> Id { keyboard_key(ctx).with("platform-ime") }

fn retire_property_ime(ctx: &egui::Context) {
    let key = property_ime_key(ctx);
    ctx.data_mut(|d| {
        let scope = d.get_temp_mut_or_default::<PropertyImeScope>(key);
        scope.retired |= scope.composing;
        scope.composing = false;
        scope.owner = None;
    });
}

// On the first ownerless frame, an outstanding old composition has no
// right to a new page. Do not touch ordinary text or a new IME Enabled edge.
fn fence_retired_property_ime(ctx: &egui::Context) {
    use egui::{Event, ImeEvent};
    let key = property_ime_key(ctx);
    let Some(mut scope) = ctx.data(|d| d.get_temp::<PropertyImeScope>(key)) else { return; };
    if !scope.retired || scope.owner.is_some() { return; }
    ctx.input_mut(|input| input.events.retain(|event| {
        if !scope.retired { return true; }
        match event {
            Event::Ime(ImeEvent::Enabled) => { scope.retired = false; true },
            Event::Ime(ImeEvent::Commit(_) | ImeEvent::Disabled) => { scope.retired = false; false },
            Event::Ime(_) => false,
            _ => true,
        }
    }));
    ctx.data_mut(|d| d.insert_temp(key, scope));
}

fn route_property_ime(ctx: &egui::Context, owner: &PropertyKeyboard, mut nav: super::osk::OskInput)
    -> super::osk::OskInput {
    use egui::{Event, ImeEvent, Key};
    let key = property_ime_key(ctx);
    let mut scope = ctx.data(|d| d.get_temp::<PropertyImeScope>(key)).unwrap_or_default();
    if scope.owner.as_ref() != Some(owner) {
        scope.retired |= scope.composing;
        scope.composing = false;
        scope.owner = Some(owner.clone());
    }
    let frame = ctx.cumulative_frame_nr();
    let accept = super::handoff::focused(ctx) && ctx.current_pass_index() == 0
        && !ctx.will_discard() && scope.frame != Some(frame);
    scope.frame = Some(frame);
    let mut owns_edit = scope.composing;
    let mut cancel_native = false;
    ctx.input_mut(|input| {
        let native = scope.composing || input.events.iter().any(|event| matches!(event,
            Event::Ime(ImeEvent::Preedit { text, .. }) if !text.is_empty()));
        cancel_native = nav.back && native;
        if !accept || cancel_native {
            scope.retired |= native;
            scope.composing = false;
        }
        let mut events = Vec::new();
        for event in std::mem::take(&mut input.events) {
            match event {
                Event::Ime(ImeEvent::Enabled) => {
                    if accept && !nav.back { scope.retired = false; scope.composing = false; }
                    owns_edit = true;
                }
                Event::Ime(ImeEvent::Preedit { text, .. }) => {
                    if accept && !nav.back && !scope.retired { scope.composing = !text.is_empty(); }
                    owns_edit = true;
                }
                Event::Ime(ImeEvent::Commit(text)) => {
                    let retired = scope.retired;
                    scope.retired = false;
                    scope.composing = false;
                    owns_edit = true;
                    if accept && !nav.back && !retired { events.push(Event::Text(text)); }
                }
                Event::Ime(ImeEvent::Disabled) => {
                    owns_edit |= scope.composing || scope.retired;
                    scope.composing = false; scope.retired = false;
                }
                Event::Ime(_) => { owns_edit = true; }
                Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut => {
                    owns_edit = true;
                    if accept && !nav.back { events.push(event); }
                }
                Event::Key { key: Key::Backspace, .. } if native || nav.back || !accept => {},
                Event::Key { .. } if nav.back || !accept => {},
                _ => events.push(event),
            }
        }
        if owns_edit {
            events.retain(|event| !matches!(event, Event::Key { key: Key::Enter, .. }));
        }
        input.events = events;
    });
    ctx.data_mut(|d| d.insert_temp(key, scope));
    if cancel_native || !accept { return super::osk::OskInput::default(); }
    if owns_edit && !nav.back {
        // Root already mapped physical Enter/RT before this field's edit.
        // A committed text/IME frame cannot also activate a keyboard cap.
        nav.confirm = false; nav.rt = false; nav.lt = false;
        nav.physical_triggers = [false; 2];
    }
    nav
}

const PROPERTY_TEXT_LIMIT: usize = 4096;

// Do not truncate an existing long path or partially accept an oversized
// insert. Reductions of an existing overlimit value remain editable; Save
// separately rejects an explicitly modified value still over the limit.
fn keep_property_edit(osk: &mut super::osk::OskState, text: &mut String,
    before: String, caret: usize, selected_all: bool) -> bool {
    if *text != before && text.chars().count() > PROPERTY_TEXT_LIMIT
        && text.chars().count() >= before.chars().count() {
        *text = before;
        osk.caret = caret.min(text.chars().count());
        osk.selected_all = selected_all;
        false
    } else { true }
}

type FieldInput = (PropertyKeyboard, u64, super::osk::OskInput);

pub(super) fn route_property_keyboard(
    ctx: &egui::Context, owner: PropertyKeyboard, presses: &mut Vec<(super::Press, bool)>,
) {
    use super::Press;
    let mut nav = super::osk::OskInput::default();
    // An egui owner may have retained the raw Escape instead of mapping it
    // to B. One cancellation wins over any adjacent A/trigger or duplicate B.
    nav.back = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    presses.retain(|&(press, keys)| {
        if matches!(press, Press::Move(_) | Press::A | Press::B | Press::ToggleOsk
            | Press::X | Press::Y | Press::Lt | Press::Rt | Press::Lb | Press::Rb | Press::L3) {
            nav.handle_press(press, keys);
            false
        } else { true }
    });
    if nav.back {
        nav = super::osk::OskInput { back: true, ..Default::default() };
        presses.clear();
    }
    if super::handoff::focused(ctx) && ctx.current_pass_index() == 0 && !ctx.will_discard() {
        let key = keyboard_key(ctx).with("input");
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(key, Some((owner, frame, nav))));
    }
}

fn take_property_input(ctx: &egui::Context, owner: &PropertyKeyboard) -> Option<super::osk::OskInput> {
    let key = keyboard_key(ctx).with("input");
    let (shown, frame, nav) = ctx.data_mut(|d| d.remove_temp::<Option<FieldInput>>(key).flatten())?;
    (shown == *owner && frame == ctx.cumulative_frame_nr() && ctx.current_pass_index() == 0
        && !ctx.will_discard() && super::handoff::focused(ctx)).then_some(nav)
}

#[cfg(test)]
mod property_keyboard_tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use super::super::{Press, osk, pinyin::Pinyin};

    fn owner() -> PropertyKeyboard {
        PropertyKeyboard {
            visit: ShortcutVisit { owner: 7, key: Id::new("synthetic"), nonce: 8, login: 9, launch_epoch: 10 },
            epoch: 11, slot: 2, opened: 12,
        }
    }

    #[test]
    fn w52_shortcut_keyboard_rejects_foreign_routes_and_replaced_fields() {
        let field = owner();
        let page = field.visit.route("properties");
        assert!(field.matches(&page, 11, Some(7), 9, 10));
        assert!(!field.matches(&field.visit.route("manage"), 11, Some(7), 9, 10));
        for (visit, who, login, launch) in [
            (12, 7, 9, 10), (11, 6, 9, 10), (11, 7, 8, 10), (11, 7, 9, 11),
        ] {
            assert!(!field.matches(&page, visit, Some(who), login, launch));
        }
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |_| {
            for other in [PropertyKeyboard { slot: 3, ..owner() }, PropertyKeyboard { opened: 13, ..owner() }] {
                let mut edges = vec![(Press::B, false)];
                route_property_keyboard(&ctx, owner(), &mut edges);
                assert!(edges.is_empty());
                assert!(take_property_input(&ctx, &other).is_none());
                assert!(take_property_input(&ctx, &field).is_none());
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_shortcut_property_origin_same_name_reorder_recreation_and_missing_readback() {
        let field = owner();
        let named_record = (17, 2, "Same title", "  \"fixture workdir\"  ", "--fixture");
        let other_row = (23, 2, "Same title", "  \"fixture workdir\"  ", "--fixture");
        let next_version = (17, 3, "Same title", "  \"fixture workdir\"  ", "--fixture");
        let seed = || Some(ShortcutPropertyOrigin {
            visit: field.visit.clone(), page_epoch: field.epoch, expected: std::sync::Arc::new(named_record),
        });
        let check = |origin: &mut _, source, front| {
            ShortcutPropertyOrigin::observe(origin, &field.visit, field.epoch, source, front).is_some()
        };
        let mut active = seed();
        let rows = [(field.visit.key.with("other"), other_row), (field.visit.key, named_record)];
        let reordered = rows.iter().rev().find(|(key, _)| *key == field.visit.key).map(|(_, row)| row);
        assert!(check(&mut active, reordered, true));
        assert!(!check(&mut active, Some(&other_row), false));
        assert!(check(&mut active, Some(&named_record), true)); // outgoing pass did not retire
        for changed in [Some(&other_row), Some(&next_version), None] {
            let mut active = seed();
            assert!(!check(&mut active, changed, true));
            assert!(active.is_none());
            assert!(!check(&mut active, Some(&named_record), true));
        }
        assert!(check(&mut seed(), Some(&named_record), true)); // explicit new Properties open
    }


    #[test]
    fn m56k_same_title_property_error_retry_switch_and_cancel_preserve_literals() {
        // These are literal metadata values, not program paths to open or
        // arguments to execute. The source receipt carries a synthetic record
        // identity/revision and the actual property value type.
        let a = ShortcutPropertyValues {
            name: "同名游戏".into(), exe: "'/synthetic/程序 A'".into(),
            start_dir: "  \"/synthetic/work space A\"  ".into(),
            args: " --label \"旧 值\" ".into(), cover: Some(Some("fixture-cover-a".into())),
            ..Default::default()
        };
        let b = ShortcutPropertyValues {
            exe: "'/synthetic/程序 B'".into(),
            start_dir: "  \"/synthetic/work space B\"  ".into(),
            args: " --label \"另 一项\" ".into(), cover: Some(Some("fixture-cover-b".into())),
            ..a.clone()
        };
        let va = owner().visit;
        let vb = ShortcutVisit { key: va.key.with("different-entry"), nonce: va.nonce + 1, ..va.clone() };
        let a_record = (17, 2, a.clone());
        let b_record = (23, 2, b.clone());
        let mut origin = Some(ShortcutPropertyOrigin {
            visit: va.clone(), page_epoch: 11, expected: Arc::new(a_record.clone()),
        });
        let expected = ShortcutPropertyOrigin::observe(&mut origin, &va, 11, Some(&a_record), true).unwrap();
        let mut edit = expected.2.clone();
        *shortcut_property_field(&mut edit, 3) = " --label \"中文 空格".into();
        let bad = edit.clone();
        assert_eq!(edit.validate_text_fields(), Err(ShortcutPropertyField::LaunchOptions));
        assert_eq!(edit, bad, "validation cannot rewrite the user's draft");
        assert_eq!(edit.cover, a.cover);
        assert_eq!(edit.start_dir, a.start_dir);
        let rect = Rect::from_min_size(pos2(16.0, 40.0), vec2(130.0, 40.0));
        let save_stamp = |v: &ShortcutVisit, epoch, expected, values: ShortcutPropertyValues, cover| ShortcutActionStamp {
            visit: v.clone(), page_epoch: epoch, stage: "properties", action: "save",
            control: v.property_control(5), online: true,
            target: (expected, values.clone(), None::<()>, false),
            name: values.name.clone(), cover, rect, clip: rect.expand(2.0),
        };
        let bad_stamp = save_stamp(&va, 11, expected.clone(), bad.clone(), Some("fixture-cover-a".into()));
        let prior = ShortcutActionHistory { stamp: bad_stamp.clone(), frame: 101, focused: true, down: None };
        assert!(prior.permits(&bad_stamp, 102, true, true, false, false));
        assert!(prior.permits(&bad_stamp, 102, true, false, true, true));
        shortcut_property_field(&mut edit, 3).push('"');
        assert_eq!(edit.args, " --label \"中文 空格\"");
        assert_eq!(edit.validate_text_fields(), Ok(()));
        let corrected = save_stamp(&va, 11, expected.clone(), edit.clone(), Some("fixture-cover-a".into()));
        for (fresh, release, click) in [(true, false, false), (false, true, true)] {
            assert!(!prior.permits(&corrected, 102, true, fresh, release, click),
                "an old confirmation cannot spend a corrected draft on the same frame");
        }
        let settled = ShortcutActionHistory { stamp: corrected.clone(), frame: 102, focused: true, down: None };
        assert!(settled.permits(&corrected, 103, true, true, false, false));
        // A changed displayed cover alone is also a different save witness.
        let changed_cover = ShortcutActionStamp { cover: Some("fixture-cover-b".into()), ..corrected.clone() };
        assert!(!settled.permits(&changed_cover, 103, true, false, true, true));
        let key_args = PropertyKeyboard { visit: va.clone(), epoch: 11, slot: 3, opened: 99 };
        assert!(key_args.matches(&va.route("properties"), 11, Some(va.owner), va.login, va.launch_epoch));
        assert!(!key_args.matches(&vb.route("properties"), 12, Some(vb.owner), vb.login, vb.launch_epoch));

        // An outgoing paint can't retire its origin; the front wrong row does,
        // and returning to the original source doesn't rearm it.
        assert!(ShortcutPropertyOrigin::observe(&mut origin, &vb, 12, Some(&b_record), false).is_none());
        assert!(ShortcutPropertyOrigin::observe(&mut origin, &va, 11, Some(&a_record), true).is_some());
        assert!(ShortcutPropertyOrigin::observe(&mut origin, &vb, 12, Some(&b_record), true).is_none());
        assert!(ShortcutPropertyOrigin::observe(&mut origin, &va, 11, Some(&a_record), true).is_none());
        // Explicit open on B yields its own unchanged args and cover, never A's edit.
        let mut next = Some(ShortcutPropertyOrigin {
            visit: vb.clone(), page_epoch: 12, expected: Arc::new(b_record.clone()),
        });
        let b_expected = ShortcutPropertyOrigin::observe(&mut next, &vb, 12, Some(&b_record), true).unwrap();
        assert_eq!(b_expected.2, b);
        assert_ne!(b_expected.2.args, edit.args);
        assert_ne!(b_expected.2.cover, edit.cover);
        let b_stamp = save_stamp(&vb, 12, b_expected.clone(), b_expected.2.clone(), Some("fixture-cover-b".into()));
        assert!(!settled.permits(&b_stamp, 103, true, false, true, true));
        // Cancel/reopen: even identical saved literals and cover won't reuse the
        // earlier visit's input/history. Origin is explicitly rearmed.
        next = None;
        assert!(ShortcutPropertyOrigin::observe(&mut next, &vb, 12, Some(&b_record), true).is_none());
        let reopened = ShortcutVisit { nonce: va.nonce + 2, ..va.clone() };
        let mut reopened_origin = Some(ShortcutPropertyOrigin {
            visit: reopened.clone(), page_epoch: 13, expected: Arc::new(a_record.clone()),
        });
        let a_fresh = ShortcutPropertyOrigin::observe(&mut reopened_origin, &reopened, 13, Some(&a_record), true).unwrap();
        assert_eq!(a_fresh.2, a);
        assert_ne!(a_fresh.2.args, edit.args);
        let reopened_stamp = save_stamp(&reopened, 13, a_fresh.clone(), a_fresh.2.clone(), Some("fixture-cover-a".into()));
        assert!(!settled.permits(&reopened_stamp, 103, true, true, false, false));
        assert!(!settled.permits(&reopened_stamp, 103, true, false, true, true));
    }

    #[test]
    fn w52_shortcut_property_origin_refuses_other_owner_login_key_epoch_and_old_press() {
        let field = owner();
        let record = (7, 2, "Same title");
        let origin = ShortcutPropertyOrigin {
            visit: field.visit.clone(), page_epoch: field.epoch, expected: std::sync::Arc::new(record),
        };
        assert!(origin.accepts(&field.visit, field.epoch, Some(&record)));
        for changed in [
            ShortcutVisit { owner: 8, ..field.visit.clone() },
            ShortcutVisit { login: field.visit.login + 1, ..field.visit.clone() },
            ShortcutVisit { launch_epoch: field.visit.launch_epoch + 1, ..field.visit.clone() },
            ShortcutVisit { nonce: field.visit.nonce + 1, ..field.visit.clone() },
            ShortcutVisit { key: field.visit.key.with("recreated"), ..field.visit.clone() },
        ] {
            assert!(!origin.accepts(&changed, field.epoch, Some(&record)));
        }
        assert!(!origin.accepts(&field.visit, field.epoch + 1, Some(&record)));
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(90.0, 36.0));
        let stamp = ShortcutActionStamp {
            visit: field.visit.clone(), page_epoch: field.epoch, stage: "properties", action: "property-args",
            control: field.visit.property_control(field.slot), online: true, target: origin.expected.clone(),
            name: String::new(), cover: None, rect, clip: rect.expand(2.0),
        };
        let prior = ShortcutActionHistory { stamp: stamp.clone(), frame: 12, focused: true, down: None };
        assert!(prior.permits(&stamp, 13, true, true, false, false));
        assert!(prior.permits(&stamp, 13, true, false, true, true));
        let changed = ShortcutActionStamp { target: std::sync::Arc::new((9, 2, "Same title")), ..stamp.clone() };
        let reopened = ShortcutActionStamp { page_epoch: field.epoch + 1, ..stamp.clone() };
        for stale in [changed, reopened] {
            assert!(!prior.permits(&stale, 13, true, true, false, false));
            assert!(!prior.permits(&stale, 13, true, false, true, true));
        }
        assert!(!prior.permits(&stamp, 14, true, true, false, false));
    }

    #[test]
    fn w52_shortcut_property_retire_clears_old_osk_input_without_canceling_new_owner() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let field = owner();
        let back = field.visit.detail_control("properties", "back-fixture");
        let mut bp = BigPicture::default();
        bp.focus.current = Some(field.visit.property_control(field.slot));
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if ctx.current_pass_index() != 0 { return; }
            let key = keyboard_key(&ctx);
            ctx.data_mut(|d| d.insert_temp(key, field.clone()));
            let mut old_input = vec![(Press::A, false), (Press::Rt, false)];
            route_property_keyboard(&ctx, field.clone(), &mut old_input);
            assert!(old_input.is_empty());
            retire_shortcut_properties_to_back(&mut bp, ui, back);
            assert_eq!(bp.focus.current, Some(back));
            assert!(ctx.data(|d| d.get_temp::<PropertyKeyboard>(key)).is_none());
            assert!(take_property_input(&ctx, &field).is_none());
            let next = PropertyKeyboard { epoch: field.epoch + 1, opened: field.opened + 1, ..field.clone() };
            let mut new_input = vec![(Press::B, false), (Press::A, false)];
            route_property_keyboard(&ctx, next.clone(), &mut new_input);
            let next_input = take_property_input(&ctx, &next).unwrap();
            assert!(next_input.back && !next_input.confirm && !next_input.rt);
            assert!(take_property_input(&ctx, &next).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_shortcut_native_ime_cancel_late_commit_and_exact_same_frame_text() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let field = owner();
        let mut state = osk::OskState::default();
        state.configure_private_field_pinyin(true, false);
        let original = "  \"/synthetic/game path.exe\"  ".to_owned();
        let mut draft = original.clone();
        state.sync_target(field.visit.property_control(field.slot), &draft);
        let inner = Rect::from_min_size(pos2(15.0, 20.0), vec2(150.0, 48.0));
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        for (index, events, nav) in [
            (0, vec![preedit()], osk::OskInput { confirm: true, ..Default::default() }),
            (1, vec![Event::Text("OLD".into()), key(Key::Delete)], osk::OskInput { back: true, ..Default::default() }),
            (2, vec![Event::Ime(ImeEvent::Commit("late".into())), key(Key::Enter)], osk::OskInput { rt: true, ..Default::default() }),
            (3, vec![Event::Ime(ImeEvent::Enabled), preedit(), Event::Ime(ImeEvent::Commit("  \u{4f60}\u{597d} \"quote\"  ".into())), key(Key::Enter)],
                osk::OskInput { rt: true, ..Default::default() }),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0,0.0),vec2(400.0,180.0))),
                focused: true, events, ..Default::default() }, |ui| {
                if ctx.current_pass_index() == 0 {
                    let nav = route_property_ime(ui.ctx(), &field, nav);
                    assert!(!nav.back && !nav.confirm && !nav.rt);
                    let before = draft.clone(); let caret = state.caret; let selected = state.selected_all;
                    osk::edit_physical_segment(&mut state, &mut draft, ui.ctx(), true, false, true, false);
                    assert!(keep_property_edit(&mut state, &mut draft, before, caret, selected));
                }
                if index != 3 { assert_eq!(draft.as_bytes(), original.as_bytes()); }
                else { assert_eq!(draft, format!("{original}  \u{4f60}\u{597d} \"quote\"  ")); }
                state.selected_all = true;
                osk::paint_single_line_field(ui.painter(), inner, &draft, "", ui::widgets::font(27.0),
                    &ui::Theme::default(), 0.0, true, state.caret, state.selected_all);
                state.selected_all = false;
            });
            textures.finish(&mut out);
            let shape = out.shapes.iter().find_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if text.galley.job.text == draft => Some((entry.clip_rect, text)),
                _ => None,
            }).expect("current literal value painted in original field this frame");
            assert!(!shape.1.galley.elided);
            assert!(inner.expand2(vec2(4.0,2.0)).contains_rect(shape.0));
        }
    }

    #[test]
    fn w52_property_retired_composition_cannot_enter_next_owner_text() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let field = owner();
        let mut out = ctx.run_ui(egui::RawInput { focused: true, events: vec![egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "old".into(), active_range_chars: None })], ..Default::default() }, |_| {
            if ctx.current_pass_index() != 0 { return; }
            route_property_ime(&ctx, &field, osk::OskInput::default());
            retire_property_ime(&ctx);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { focused: true, events: vec![egui::Event::Ime(egui::ImeEvent::Commit("late".into())),
            egui::Event::Text("fresh".into())], ..Default::default() }, |_| {
            if ctx.current_pass_index() != 0 { return; }
            fence_retired_property_ime(&ctx);
            assert!(ctx.input(|i| !i.events.iter().any(|e| matches!(e, egui::Event::Ime(_)))));
            assert!(ctx.input(|i| i.events.contains(&egui::Event::Text("fresh".into()))));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_property_long_literal_open_and_rejected_edit_never_truncate_original() {
        let mut state = osk::OskState::default();
        let original = format!("  \"{}\"  ", "x".repeat(4100));
        let mut draft = original.clone();
        let caret = draft.chars().count(); state.caret = caret;
        assert!(keep_property_edit(&mut state, &mut draft, original.clone(), caret, false));
        assert_eq!(draft, original);
        draft.push_str("  suffix");
        assert!(!keep_property_edit(&mut state, &mut draft, original.clone(), caret, false));
        assert_eq!(draft.as_bytes(), original.as_bytes());
        assert_eq!(state.caret, caret);
        let mut bounded = "x".repeat(PROPERTY_TEXT_LIMIT - 1);
        let before = bounded.clone(); bounded.push_str("two");
        assert!(!keep_property_edit(&mut state, &mut bounded, before.clone(), 2, true));
        assert_eq!(bounded, before); assert_eq!(state.caret, 2); assert!(state.selected_all);
    }

    #[test]
    fn w53_shortcut_props_multifield_error_paints_only_the_scoped_reason() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 480.0));
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for scale in [1.0, 1.5] {
                for bad in [ShortcutPropertyField::LaunchOptions, ShortcutPropertyField::StartIn, ShortcutPropertyField::Name] {
                    let names = [t!("Name", @lang lang), t!("Target", @lang lang),
                        t!("Start in", @lang lang), t!("Launch Options", @lang lang)];
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let mut at = pos2(12.0, 12.0);
                        for (slot, name) in names.iter().enumerate() {
                            let r = paint_shortcut_property_heading(ui.painter(), at, name, slot,
                                Some(bad), lang, &theme, scale, 155.0);
                            at.y = r.bottom() + 7.0;
                        }
                    });
                    textures.finish(&mut out);
                    let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                        _ => None,
                    }).collect();
                    for (slot, name) in names.iter().enumerate() {
                        let expected = if slot == bad.slot() { bad.message(lang) } else { *name };
                        assert!(texts.contains(&expected), "missing Properties heading: {expected}");
                    }
                }
            }
        }
    }

    #[test]
    fn w53_shortcut_props_error_locates_only_the_rejected_visible_visit_field() {
        use ShortcutPropertyField::*;
        let visit = owner().visit;
        let clip = Rect::from_min_size(egui::Pos2::ZERO, vec2(460.0, 310.0));
        for scale in [1.0_f32, 1.5] {
            for (field, slot) in [(Name, 0), (Target, 1), (StartIn, 2), (LaunchOptions, 3)] {
                let mut bp = BigPicture::default();
                bp.focus.current = Some(visit.property_control(5));
                bp.scroller("page").pos = 640.0;
                bp.scroller("page").target = 640.0;
                let row = Rect::from_min_size(pos2(0.0, -200.0), vec2(460.0, 80.0 * scale));
                locate_shortcut_field_error(&mut bp, &visit, field, row, clip, 48.0 * scale, 8.0 * scale);
                assert_eq!(bp.focus.current, Some(visit.property_control(slot)));
                assert!(!bp.focus.by_pointer);
                let scroll = *bp.scroller("page");
                assert_eq!(scroll.pos, scroll.target);
                let shown = row.translate(vec2(0.0, 640.0 - scroll.pos));
                assert!(shown.top() >= clip.top() && shown.bottom() + 48.0 * scale <= clip.bottom());
                assert!(!bp.focus.take_press());
            }
        }
    }

    #[test]
    fn w52_shortcut_pad_back_then_escape_cancel_preedit_then_hide_without_submit() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut state = osk::OskState::default();
        state.nav_sounds = false;
        state.instant_menus = true;
        state.apply_preferences(Default::default());
        state.configure_private_field_pinyin(true, true);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let mut field = owner();
        field.slot = ShortcutPropertyField::LaunchOptions.slot();
        let mut fields = ShortcutPropertyValues { name: "Keep 精确 name".into(),
            exe: "/synthetic/tool".into(), start_dir: "\"/synthetic/work dir\"".into(),
            args: "fixture".into(), ..Default::default() };
        let original = fields.clone();
        let mut draft = std::mem::take(shortcut_property_field(&mut fields, field.slot));
        state.sync_target(field.visit.property_control(field.slot), &draft);
        let mut spelling = Pinyin::default();
        let _ = spelling.push('n');
        let _ = spelling.push('i');
        state.retry_rejected_word(spelling.spelling(), &[osk::OverlayAction::Char('字')]);
        assert!(state.composing());
        for escape in [false, true] {
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            if escape {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = ctx.run_ui(raw, |ui| {
                if ctx.current_pass_index() != 0 { return; }
                let mut edges = if escape { vec![] } else {
                    vec![(Press::A, false), (Press::B, false), (Press::Rt, false)]
                };
                route_property_keyboard(&ctx, field.clone(), &mut edges);
                assert!(edges.is_empty());
                let input = take_property_input(&ctx, &field).unwrap();
                assert!(input.back && !input.confirm && !input.rt);
                assert!(take_property_input(&ctx, &field).is_none());
                let actions = osk::draw_overlay(&mut state, ui, &ui::Theme::default(), 1.0,
                    screen, if escape { 2.0 } else { 1.0 }, "Done", input);
                if escape {
                    assert_eq!(actions, [osk::OverlayAction::Hide]);
                } else {
                    assert!(actions.is_empty());
                }
                for action in actions {
                    let result = osk::apply_overlay_action(&mut state, &mut draft, action, Some(4096), false);
                    assert!(!result.submitted);
                }
                assert!(!state.composing());
                assert_eq!(draft, "fixture");
            });
            textures.finish(&mut out);
        }
        *shortcut_property_field(&mut fields, field.slot) = draft;
        assert_eq!(fields, original);
    }
}

fn shortcut_property_field(values: &mut crate::builtin::library::ShortcutPropertyValues, n: usize) -> &mut String {
    match n { 0 => &mut values.name, 1 => &mut values.exe, 2 => &mut values.start_dir, _ => &mut values.args }
}

// A validated local edit can change the Library key. Re-key only the exact
// ancestors of this Properties visit and their saved controls; a sibling
// shortcut with the same name or artwork is not related to this stack.
fn reanchor_edited_shortcut(bp: &mut BigPicture, old: &ShortcutVisit, next: &ShortcutVisit) {
    if old.key == next.key { return; }
    let Some(depth) = bp.stack.iter().position(|page| *page == old.route("detail")) else { return };
    let parent = depth.checked_sub(1).and_then(|i| bp.stack.get(i)).cloned().unwrap_or(Page::Tab(bp.tab));
    if let Some(key) = bp.memory.get_mut(&parent.key()).filter(|key| **key == old.key) {
        *key = next.key;
    }
    for (stage, actions) in [
        ("detail", &["back", "play", "manage"][..]),
        ("manage", &["back", "properties", "cover", "clear"][..]),
    ] {
        let old_page = old.route(stage);
        let Some(page) = bp.stack.iter_mut().skip(depth).find(|page| **page == old_page) else { continue };
        let next_page = next.route(stage);
        *page = next_page.clone();
        let old_state = old_page.key();
        let next_state = next_page.key();
        if let Some(focus) = bp.memory.remove(&old_state)
            && let Some(action) = actions.iter().find(|&&action| focus == old.detail_control(stage, action))
        {
            bp.memory.insert(next_state.clone(), next.detail_control(stage, action));
        }
        if let Some(scroll) = bp.scroll.remove(&format!("{old_state}/page")) {
            bp.scroll.insert(format!("{next_state}/page"), scroll);
        }
    }
}

// Closed fields display the beginning of their own value, not the viewport
// around the shared OSK caret left by whichever other field was edited last.
fn paint_shortcut_property_preview(
    p: &egui::Painter, inner: Rect, value: &str, font: egui::FontId, color: egui::Color32,
) {
    if !inner.is_positive() { return; }
    let galley = paint::layout_line(p, value, font, color, inner.width());
    let origin = egui::Align2::LEFT_CENTER.anchor_size(inner.left_center(), galley.size()).min
        - galley.rect.min.to_vec2();
    // These values can contain local paths. Do not record them in QA.
    p.with_clip_rect(inner.intersect(p.clip_rect())).galley(origin, galley, color);
}

/// Label for the Compatibility row: uses the active catalog title when found,
/// otherwise retains and labels an existing unavailable stored pin without
/// selecting another runtime.
fn shortcut_runtime_pin_label(
    compatible: &[(Option<String>, String)],
    pin: &Option<String>,
) -> String {
    if let Some((_, title)) = compatible.iter().find(|(candidate, _)| candidate == pin) {
        return title.clone();
    }
    match pin.as_deref().map(str::trim).filter(|raw| {
        !raw.is_empty() && raw.len() <= 256
            && !raw.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
    }) {
        Some(raw) => format!("{raw} ({})", t!("Unavailable")),
        None => t!("Unavailable").to_owned(),
    }
}

type ShortcutRuntimeRows = Arc<Vec<(Option<String>, String)>>;
type ShortcutRuntimeReceipt = Arc<OnceLock<ShortcutRuntimeCompletion>>;

const SHORTCUT_RUNTIME_TTL: Duration = Duration::from_secs(5);
const SHORTCUT_RUNTIME_TIMEOUT: Duration = Duration::from_secs(8);
const SHORTCUT_RUNTIME_RETRY: Duration = Duration::from_millis(250);

struct ShortcutRuntimeCompletion {
    finished: Instant,
    rows: Option<ShortcutRuntimeRows>,
}

#[derive(Clone)]
struct ShortcutRuntimeJob {
    started: Instant,
    verification: Option<ShortcutPropertyValues>,
    receipt: ShortcutRuntimeReceipt,
}

#[derive(Clone, Default)]
struct ShortcutRuntimeRead {
    observed: Option<Instant>,
    verified: Option<ShortcutPropertyValues>,
    requested: Option<(Instant, ShortcutPropertyValues)>,
    pending: Option<ShortcutRuntimeJob>,
    retry_at: Option<Instant>,
}

impl ShortcutRuntimeRead {
    fn fresh(&self, now: Instant) -> bool {
        self.observed.is_some_and(|at| now.saturating_duration_since(at) < SHORTCUT_RUNTIME_TTL)
    }

    fn can_save_pin(&self, now: Instant, values: &ShortcutPropertyValues) -> bool {
        self.fresh(now) && self.verified.as_ref() == Some(values)
    }

    fn verifying(&self) -> bool { self.requested.is_some() }

    fn request_verification(&mut self, now: Instant, values: &ShortcutPropertyValues) {
        if !self.verifying() {
            self.verified = None;
            self.requested = Some((now, values.clone()));
            self.retry_at = None;
        }
    }

    fn advance(&mut self, now: Instant, values: &ShortcutPropertyValues,
        start: impl FnOnce(ShortcutRuntimeReceipt) -> bool,
    ) -> Option<ShortcutRuntimeRows> {
        if !self.fresh(now) || self.verified.as_ref().is_some_and(|current| current != values) {
            self.verified = None;
        }
        if self.requested.as_ref().is_some_and(|(_, current)| current != values) {
            self.requested = None;
            if self.pending.as_ref().is_some_and(|job| job.verification.is_some()) {
                self.pending = None;
            }
        }

        if let Some(job) = self.pending.as_ref() {
            let expired = |at: Instant| at.saturating_duration_since(job.started) >= SHORTCUT_RUNTIME_TIMEOUT;
            let done = job.receipt.get();
            if let Some(done) = done.filter(|done| !expired(done.finished))
                && let Some(rows) = done.rows.clone()
            {
                self.observed = Some(done.finished);
                if let Some(target) = &job.verification {
                    self.verified = rows.iter().any(|(candidate, _)| candidate == &target.pin)
                        .then(|| target.clone());
                    self.requested = None;
                }
                self.pending = None;
                self.retry_at = None;
                return Some(rows);
            }
            if done.is_some() || expired(now) {
                self.pending = None;
                self.observed = None;
                self.verified = None;
                self.requested = None;
                self.retry_at = Some(now + SHORTCUT_RUNTIME_TTL);
            } else {
                return None;
            }
        }

        if self.requested.as_ref().is_some_and(|(at, _)| now.saturating_duration_since(*at) >= SHORTCUT_RUNTIME_TIMEOUT) {
            self.requested = None;
        }
        if (self.verifying() || !self.fresh(now))
            && self.retry_at.is_none_or(|retry| now >= retry)
        {
            let receipt = Arc::new(OnceLock::new());
            if start(receipt.clone()) {
                self.pending = Some(ShortcutRuntimeJob {
                    started: now, verification: self.requested.as_ref().map(|(_, values)| values.clone()), receipt,
                });
                self.retry_at = None;
            } else {
                self.retry_at = Some(now + SHORTCUT_RUNTIME_RETRY);
            }
        }
        None
    }

    fn next_wake(&self, now: Instant) -> Duration {
        if self.pending.is_none() && self.retry_at.is_none() && self.verifying() {
            return Duration::ZERO;
        }
        self.pending.as_ref().map(|job| job.started + SHORTCUT_RUNTIME_TIMEOUT)
            .or(self.retry_at).or_else(|| self.observed.map(|at| at + SHORTCUT_RUNTIME_TTL))
            .map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
    }
}

static SHORTCUT_RUNTIME_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);

struct ShortcutRuntimeScanPermit;
impl Drop for ShortcutRuntimeScanPermit {
    fn drop(&mut self) { SHORTCUT_RUNTIME_SCAN_ACTIVE.store(false, Ordering::Release); }
}

fn start_shortcut_runtime_scan(rt: &tokio::runtime::Runtime, ctx: &egui::Context,
    receipt: ShortcutRuntimeReceipt,
) -> bool {
    if SHORTCUT_RUNTIME_SCAN_ACTIVE.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return false;
    }
    let permit = ShortcutRuntimeScanPermit;
    let ctx = ctx.clone();
    rt.spawn_blocking(move || {
        // Use genuine uncached discovery, not the process-wide five-second
        // cache used by other consumers. This closure does no profile writes.
        #[cfg(not(windows))]
        let rows = local::find_steam_root().map(|root| {
            crate::builtin::library::non_steam_runtime_catalog_from(true,
                local::compat::compat_tools(&root).into_iter().map(|tool| (tool.name, tool.display)))
        });
        #[cfg(windows)]
        let rows = Some(crate::builtin::library::non_steam_runtime_catalog_from(false, std::iter::empty()));
        let _ = receipt.set(ShortcutRuntimeCompletion { finished: Instant::now(), rows: rows.map(Arc::new) });
        drop(permit);
        ctx.request_repaint();
    });
    true
}

/// Refresh an open editor's runtime catalog when discovery changes.
/// Returns `true` iff the active catalog changed.
/// - An unchanged stored pin (even unavailable) is retained untouched.
/// - A changed draft pin that still exists in the refreshed catalog survives
///   reorders by identity.
/// - A changed draft pin that disappeared from discovery is retired back to the
///   stored pin without selecting another runtime.
fn refresh_shortcut_runtime_catalog(
    editor: &mut ShortcutPropertiesEditor,
    live_catalog: impl Into<ShortcutRuntimeRows>,
) -> bool {
    let live_catalog = live_catalog.into();
    if editor.compatible == live_catalog {
        return false;
    }
    editor.compatible = live_catalog;
    if editor.values.pin != editor.expected.values.pin
        && !editor.compatible.iter().any(|(candidate, _)| candidate == &editor.values.pin)
    {
        editor.values.pin = editor.expected.values.pin.clone();
    }
    true
}

fn shortcut_runtime_can_cycle(
    compatible: &[(Option<String>, String)],
    pin: &Option<String>,
) -> bool {
    compatible.len() > 1
        || (!compatible.is_empty() && !compatible.iter().any(|(candidate, _)| candidate == pin))
}

fn next_shortcut_runtime_pin(
    compatible: &[(Option<String>, String)],
    current: &Option<String>,
) -> Option<Option<String>> {
    if !shortcut_runtime_can_cycle(compatible, current) {
        return None;
    }
    let index = compatible.iter().position(|(candidate, _)| candidate == current)
        .map_or(0, |i| (i + 1) % compatible.len());
    Some(compatible[index].0.clone())
}

fn shortcut_runtime_pin_allowed(
    expected: &ShortcutPropertyValues,
    values: &ShortcutPropertyValues,
    compatible: &[(Option<String>, String)],
) -> bool {
    values.pin == expected.pin
        || compatible.iter().any(|(candidate, _)| candidate == &values.pin)
}

type ShortcutCompatStampTarget = (
    std::sync::Arc<ShortcutPropertyDraft>,
    Option<String>,
    ShortcutRuntimeRows,
);
type ShortcutSaveStampTarget = (
    std::sync::Arc<ShortcutPropertyDraft>,
    ShortcutPropertyValues,
    Option<ShortcutRuntimeRows>,
    bool,
);

fn retire_shortcut_runtime_inputs(ui: &Ui, include_save: bool) {
    let compat = shortcut_action_cache(ui, "property-compat");
    let save = shortcut_action_cache(ui, "save");
    ui.ctx().data_mut(|d| {
        d.remove::<ShortcutActionHistory<ShortcutCompatStampTarget>>(compat);
        if include_save {
            d.remove::<ShortcutActionHistory<ShortcutSaveStampTarget>>(save);
        }
    });
}

fn paint_shortcut_property_heading(
    p: &egui::Painter, at: egui::Pos2, label: &str, slot: usize,
    error: Option<ShortcutPropertyField>, lang: i18n::Lang, t: &ui::Theme, s: f32, width: f32,
) -> Rect {
    let reason = error.filter(|field| field.slot() == slot);
    let heading = reason.map_or(label, |field| field.message(lang));
    paint::wrapped(p, at, heading, ui::widgets::font_semibold(17.0 * s),
        if reason.is_some() { t.danger } else { t.text }, width,
        if reason.is_some() { usize::MAX } else { 2 })
}

// Field failures are view state, not a new input ticket. Locate the rejected
// row once, revealing its localized heading even if Save was on another screen.
fn locate_shortcut_field_error(
    bp: &mut BigPicture, visit: &ShortcutVisit, field: ShortcutPropertyField,
    mut row: Rect, clip: Rect, message_height: f32, margin: f32,
) {
    bp.focus.pause_frame();
    bp.focus.current = Some(visit.property_control(field.slot()));
    bp.focus.by_pointer = false;
    // Measured field and heading from this pass plus room for the wrapped reason.
    row.max.y += message_height;
    if row.is_positive() && clip.is_positive() && !clip.contains_rect(row) {
        let scroll = bp.scroller("page");
        let start = row.top() - clip.top() + scroll.pos;
        scroll.reveal(start, start + row.height(), clip.height(), margin);
        scroll.pos = scroll.target;
    }
}

// Keep the original short face at normal text size. An expanded readback
// must not determine the activation geometry (even an unbroken saved key).
fn shortcut_runtime_compat_face<'a>(
    ui: &Ui, full: &'a str, compact: &'a str, gear: &'a str, width: f32,
    scale: f32, text_factor: f32,
) -> (Option<(Option<&'a str>, &'a str)>, bool) {
    if text_factor == 1.0 && paint::pill_width(ui, true, full, scale) <= width {
        return (Some((Some(gear), full)), false);
    }
    for (icon, label) in [(Some(gear), compact), (None, compact), (Some(gear), "")] {
        if paint::pill_width(ui, icon.is_some(), label, scale) <= width {
            return (Some((icon, label)), true);
        }
    }
    (None, true)
}

fn shortcut_runtime_status_galley(
    painter: &egui::Painter, text: &str, color: egui::Color32, width: f32, text_scale: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(),
        ui::widgets::font(18.0 * text_scale), color, width);
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    painter.layout_job(job)
}

fn shortcut_properties_page(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, mut y: f32,
    visit: ShortcutVisit, row: &crate::builtin::library::ShortcutRow,
) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let front = bp.active && bp.page() == visit.route("properties")
        && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard();
    let back_id = Id::unique(("shortcut-property-back", visit.owner, visit.key, visit.nonce));
    let mut origin = ui.ctx().data(|d| d.get_temp::<LiveShortcutPropertyOrigin>(shortcut_property_origin_id()))
        .filter(|origin| origin.visit == visit && origin.page_epoch == bp.page_focus_epoch);
    let old = ui.ctx().data(|d| d.get_temp::<ShortcutPropertiesEditor>(shortcut_properties_editor_id()))
        .filter(|editor| editor.visit == visit && editor.page_epoch == bp.page_focus_epoch);
    let source = origin.as_ref().and_then(|_| read_shortcut_property_source(f, &visit));
    let had_origin = origin.is_some();
    let expected = ShortcutPropertyOrigin::observe(&mut origin, &visit, bp.page_focus_epoch, source.as_ref(), front);
    let draft_conflicts = old.as_ref().is_some_and(|editor| Some(&editor.expected) != expected.as_ref());
    if front && ((had_origin && expected.is_none()) || draft_conflicts) {
        retire_shortcut_properties_to_back(bp, ui, back_id);
    }
    let expected = expected.filter(|_| !draft_conflicts);
    let mut editor = match (old, expected) {
        (Some(editor), Some(_)) => Some(editor),
        (None, Some(expected)) => Some(ShortcutPropertiesEditor {
            visit: visit.clone(), page_epoch: bp.page_focus_epoch,
            values: expected.values.clone(), expected, keyboard: None,
            keyboard_started: 0, limit_rejected: false, field_error: None,
            compatible: Arc::new(crate::builtin::library::non_steam_runtime_catalog_from(false, std::iter::empty())),
            runtime: Default::default(),
        }),
        _ => None,
    };
    let keyboard_open = editor.as_ref().is_some_and(|editor| editor.keyboard.is_some());
    let keyboard_id = keyboard_key(ui.ctx());
    if front {
        ui.ctx().data_mut(|d| d.remove::<PropertyKeyboard>(keyboard_id));
    }
    if keyboard_open { bp.focus.pause_frame(); }
    let (_, back) = button(bp, ui, f, back_id, pos2(left, y),
        0.0, Some(icons::CARET_LEFT), t!("Cancel"), Kind::Secondary, None);
    if back.activated && !keyboard_open && front && detail_input_allowed(bp, ui, f) {
        discard_shortcut_properties(bp, ui.ctx());
        bp.back(f.now);
        return y - top + 72.0 * s;
    }
    if bp.focus.current.is_none() { bp.preferred = Some(back_id); }
    y += 85.0 * s;
    let Some(mut editor) = editor.take() else {
        let msg = if row.running {
            format!("{}. {REOPEN_SHORTCUT_PROPERTIES}", t!("Running"))
        } else {
            REOPEN_SHORTCUT_PROPERTIES.to_owned()
        };
        let r = paint::wrapped(ui.painter(), pos2(left, y), &msg,
            ui::widgets::font(18.0 * s), f.t.text_dim, width, 3);
        return r.bottom() - top + 40.0 * s;
    };
    let editor_id = |slot: usize| visit.property_control(slot);
    let live = !keyboard_open && detail_input_allowed(bp, ui, f) && !row.running
        && shortcut_action_scope_open(bp, ui, f, &visit, "properties");
    let manual_scroll = ui.input(|i| shortcut_manual_scroll(f.stick_scroll, i));
    let settled = { let scroll = bp.scroller("page"); !manual_scroll && (scroll.pos - scroll.target).abs() < 0.5 };
    let mut field_nav = None;
    if let Some(slot) = editor.keyboard {
        let field_id = editor_id(slot);
        let owner = PropertyKeyboard { visit: visit.clone(), epoch: editor.page_epoch,
            slot, opened: editor.keyboard_started };
        let ready = ui.ctx().cumulative_frame_nr() > editor.keyboard_started
            && !row.running && !editor.expected.plugin
            && shortcut_action_scope_open(bp, ui, f, &visit, "properties");
        if ready && let Some(nav) = take_property_input(ui.ctx(), &owner) {
            let nav = route_property_ime(ui.ctx(), &owner, nav);
            let text = shortcut_property_field(&mut editor.values, slot);
            bp.osk.sync_target(field_id, text);
            if !nav.back {
                let before = text.clone();
                let caret = bp.osk.caret;
                let selected_all = bp.osk.selected_all;
                super::osk::edit_physical_segment(&mut bp.osk, text, ui.ctx(), true, false, true, false);
                if *text != before {
                    editor.limit_rejected = !keep_property_edit(&mut bp.osk, text, before, caret, selected_all);
                }
            }
            field_nav = Some(nav);
        } else {
            if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
                retire_property_ime(ui.ctx());
                bp.osk.discard_presses();
            }
        }
    }
    let mut requested = None;
    let mut field_bounds = [Rect::NOTHING; 4];
    for (slot, (label, action)) in [(t!("Name"), "property-name"), (t!("Target"), "property-target"),
        (t!("Start in"), "property-start-in"), (t!("Launch Options"), "property-args")].into_iter().enumerate() {
        let r = paint_shortcut_property_heading(ui.painter(), pos2(left, y), label, slot,
            editor.field_error, i18n::language(), &f.t, s, width);
        y = r.bottom() + 6.0 * s;
        let value = shortcut_property_field(&mut editor.values, slot);
        if editor.expected.plugin {
            let text = if value.is_empty() { "—" } else { value };
            let mut job = egui::text::LayoutJob::simple(text.to_owned(),
                ui::widgets::font(17.0 * s), f.t.text_dim, width);
            job.wrap.max_rows = usize::MAX;
            job.wrap.overflow_character = None;
            let galley = ui.painter().layout_job(job);
            let h = galley.size().y;
            // Managed values stay read-only and absent from QA recording,
            // just like editable field previews.
            ui.painter().galley(pos2(left, y), galley, f.t.text_dim);
            y += h + 22.0 * s;
        } else {
            let id = editor_id(slot);
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
            field_bounds[slot] = r.union(rect);
            let controller_before = bp.focus.controller_press_on(id);
            let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
            let steam = f.is_steam_skin();
            let radius = paint::radius(if steam { 2.0 * s } else { 6.0 * s });
            if steam {
                ui.painter().rect_filled(rect, radius, egui::Color32::from_rgb(0x38, 0x3a, 0x40));
            }
            if hit.focused || !steam {
                let stroke = if hit.focused { f.t.accent } else { f.t.text_dim };
                ui.painter().rect_stroke(rect, radius, Stroke::new(s, stroke), StrokeKind::Inside);
            }
            let inner = rect.shrink(9.0 * s);
            let font = ui::widgets::font(18.0 * s);
            if editor.keyboard == Some(slot) {
                super::osk::paint_single_line_field(ui.painter(), inner, value,
                    "", font, &f.t, f.now, true, bp.osk.caret, bp.osk.selected_all);
            } else {
                paint_shortcut_property_preview(ui.painter(), inner, value, font, f.t.text);
            }
            let stamp = ShortcutActionStamp {
                visit: visit.clone(), page_epoch: editor.page_epoch, stage: "properties", action,
                control: id, online: f.app.state.online(), target: editor.expected.clone(),
                name: String::new(), cover: None, rect, clip,
            };
            if visible_shortcut_action(bp, ui, stamp, &hit, controller_before, settled, live && requested.is_none()) {
                requested = Some(slot);
            }
            y += 72.0 * s;
        }
    }
    let now = Instant::now();
    // Decky-supplied shortcut literals remain read-only; their existing
    // Aurora-owned compatibility-pin action uses the same catalog proof.
    let runtime_scope = live;
    if runtime_scope {
        let checked = editor.runtime.advance(now, &editor.values,
            |receipt| start_shortcut_runtime_scan(&f.app._rt, ui.ctx(), receipt));
        if let Some(rows) = checked {
            let freshly_verified = editor.runtime.can_save_pin(now, &editor.values);
            let had_pin_edit = editor.values.pin != editor.expected.values.pin;
            if refresh_shortcut_runtime_catalog(&mut editor, rows) {
                // A fresh scan with a different set/order is never permission
                // to save the older review. The user must review it again.
                editor.runtime.verified = None;
                retire_shortcut_runtime_inputs(ui, had_pin_edit);
                ui.ctx().request_repaint();
            } else if freshly_verified {
                // The Review action and the final Save cannot share a held A
                // or the release of the same touchscreen gesture.
                retire_shortcut_runtime_inputs(ui, true);
                ui.ctx().request_repaint();
            }
        }
        ui.ctx().request_repaint_after(editor.runtime.next_wake(now));
    } else {
        // The cached labels may be painted passively, but no receipt or
        // checked pin survives a non-editable/covered editor frame.
        editor.runtime = Default::default();
    }
    let pin_label = shortcut_runtime_pin_label(&editor.compatible, &editor.values.pin);
    let label = if runtime_scope && !editor.runtime.fresh(now) {
        let status = if editor.runtime.pending.is_some() { t!("Checking…") } else { t!("Unavailable") };
        format!("{}: {pin_label} · {status}", t!("Compatibility"))
    } else {
        format!("{}: {pin_label}", t!("Compatibility"))
    };
    let pin_id = editor_id(4);
    let pin_at = pos2(left, y);
    let text_factor = bp.settings.ensure_accessibility_loaded().ui_text_scale_factor();
    let (face, separate_status) = shortcut_runtime_compat_face(
        ui, &label, t!("Compatibility"), icons::GEAR, width, s, text_factor);
    let can_cycle_pin = runtime_scope && editor.runtime.fresh(now) && !editor.runtime.verifying()
        && shortcut_runtime_can_cycle(&editor.compatible, &editor.values.pin);
    if let Some((icon, face_label)) = face {
        let controller_before = bp.focus.controller_press_on(pin_id);
        let (slot, pick) = button(bp, ui, f, pin_id, pin_at, 0.0, icon, face_label,
            if can_cycle_pin { Kind::Secondary } else { Kind::Muted }, None);
        if separate_status && let Some(response) = &pick.response {
            response.widget_info(|| egui::WidgetInfo::labeled(
                egui::WidgetType::Button, can_cycle_pin, t!("Compatibility")));
        }
        let stamp = ShortcutActionStamp {
            visit: visit.clone(), page_epoch: editor.page_epoch, stage: "properties", action: "property-compat",
            control: pin_id, online: f.app.state.online(),
            target: (editor.expected.clone(), editor.values.pin.clone(), editor.compatible.clone()),
            name: String::new(), cover: None,
            rect: shortcut_button_hit_rect(slot.min, slot.width(), s, paint::is_steam_skin_ctx(ui.ctx())), clip,
        };
        if visible_shortcut_action(bp, ui, stamp, &pick, controller_before, settled,
            live && requested.is_none() && can_cycle_pin)
            && let Some(next_pin) = next_shortcut_runtime_pin(&editor.compatible, &editor.values.pin)
        {
            editor.values.pin = next_pin;
        }
    } else {
        retire_shortcut_runtime_inputs(ui, false);
    }
    y += 76.0 * s;
    if separate_status {
        // Use the already-sanitized readback. It is paint only, never a hit
        // target or a substitute for the unchanged catalog/visit witness.
        let galley = shortcut_runtime_status_galley(ui.painter(), &label, f.t.text, width, s * text_factor);
        let height = galley.size().y;
        ui.painter().with_clip_rect(clip).galley(pos2(left, y), galley, f.t.text);
        y += height + 12.0 * s;
    }
    let id = editor_id(5);
    let at = pos2(left, y);
    let pin_changed = editor.values.pin != editor.expected.values.pin;
    let pin_verified = editor.runtime.can_save_pin(now, &editor.values);
    let save_label = if !pin_changed || pin_verified { t!("Save") }
        else if editor.runtime.verifying() { t!("Checking…") } else { t!("Review") };
    let wanted = paint::pill_width(ui, true, save_label, s);
    let controller_before = bp.focus.controller_press_on(id);
    let dirty = editor.values != editor.expected.values;
    let too_long = [&editor.values.name, &editor.values.exe, &editor.values.start_dir, &editor.values.args]
        .into_iter().zip([&editor.expected.values.name, &editor.expected.values.exe,
            &editor.expected.values.start_dir, &editor.expected.values.args])
        .any(|(value, old)| value != old && value.chars().count() > PROPERTY_TEXT_LIMIT);
    let pin_allowed = !pin_changed || (runtime_scope && editor.runtime.fresh(now) && !editor.runtime.verifying()
        && shortcut_runtime_pin_allowed(&editor.expected.values, &editor.values, &editor.compatible));
    let (_, save) = button(bp, ui, f, id, at, 0.0, Some(icons::CHECK), save_label,
        if dirty && !too_long && pin_allowed { Kind::Primary } else { Kind::Muted }, None);
    // The previous frame must have painted this exact complete draft and active
    // runtime catalog. Input-only changes never commit on the same frame or via
    // the OSK confirm key.
    let stamp = ShortcutActionStamp {
        visit: visit.clone(), page_epoch: editor.page_epoch, stage: "properties", action: "save",
        control: id, online: f.app.state.online(),
        target: (editor.expected.clone(), editor.values.clone(),
            pin_changed.then(|| editor.compatible.clone()), pin_verified),
        name: row.name.clone(), cover: row.custom_cover.clone(),
        rect: shortcut_button_hit_rect(at, wanted, s, paint::is_steam_skin_ctx(ui.ctx())), clip,
    };
    let apply = visible_shortcut_action(bp, ui, stamp, &save, controller_before, settled,
        live && dirty && !too_long && pin_allowed && requested.is_none());
    if apply {
        if pin_changed && !pin_verified {
            editor.runtime.request_verification(now, &editor.values);
            retire_shortcut_runtime_inputs(ui, true);
            ui.ctx().request_repaint();
        } else {
            let commit_catalog = pin_changed.then_some(editor.compatible.as_slice());
            editor.runtime.verified = None;
            let result = with_library(f.app, f.actions, |lib, ctx| {
                active_shortcut_count(lib, ctx.state, visit.owner)?;
                let fresh = lib.shortcut_property_draft(visit.owner, visit.key);
                if !origin.as_ref()?.accepts(&visit, editor.page_epoch, fresh.as_ref()) { return None; }
                let saved = lib.commit_shortcut_properties_reviewed(
                    editor.expected.as_ref(),
                    editor.values.clone(),
                    commit_catalog,
                );
                Some(saved.map(|key| {
                    let readback = lib.shortcut_property_draft(visit.owner, key)
                        .filter(|draft| editor.expected.same_instance(draft) && draft.values == editor.values);
                    (key, lib.resolve_shortcut_launch_by_key(key), readback)
                }))
            }).flatten();
            match result {
                Some(Ok((key, target, readback))) => {
                    let mut next = visit.clone();
                    next.key = key;
                    reanchor_edited_shortcut(bp, &visit, &next);
                    let properties_scroll = *bp.scroller("page");
                    let can_rearm = target.is_some() && readback.is_some();
                    ui.ctx().data_mut(|d| d.insert_temp(shortcut_visit_id(),
                        BoundShortcutVisit { visit: next.clone(), target }));
                    let route = next.route("properties");
                    bp.replace_top(route.clone(), f.now);
                    if bp.page() == route && can_rearm {
                        arm_shortcut_properties(bp, ui.ctx(), next.clone(), readback);
                        *bp.scroller("page") = properties_scroll;
                        bp.focus.current = Some(next.property_control(5));
                        bp.focus.by_pointer = false;
                        bp.focus.pause_frame();
                    } else {
                        discard_shortcut_properties(bp, ui.ctx());
                    }
                    f.actions.push(Action::Toast(t!("Saved").into()));
                    ui.ctx().request_repaint();
                    return y - top + 76.0 * s;
                }
                Some(Err(ShortcutPropertySaveError::Field(field))) => {
                    editor.field_error = Some(field);
                    let reason = field.message(i18n::language());
                    let message_height = ui.painter().layout(reason.to_owned(),
                        ui::widgets::font_semibold(17.0 * s), f.t.danger, width).size().y;
                    locate_shortcut_field_error(bp, &visit, field, field_bounds[field.slot()],
                        clip, message_height, 8.0 * s);
                    retire_shortcut_runtime_inputs(ui, true);
                    ui.ctx().request_repaint();
                }
                Some(Err(ShortcutPropertySaveError::Other(error))) => {
                    editor.field_error = None;
                    f.actions.push(Action::Toast(crate::builtin::library::format_generic_io_error(error)));
                }
                None => {
                    retire_shortcut_properties_to_back(bp, ui, back_id);
                    return y - top + 76.0 * s;
                }
            }
        }
    }
    if editor.limit_rejected || too_long {
        let warning = format!("{}: {PROPERTY_TEXT_LIMIT}", t!("Character limit"));
        let r = paint::wrapped(ui.painter(), pos2(left, y + 76.0 * s), &warning,
            ui::widgets::font(17.0 * s), f.t.text_dim, width, 2);
        y = r.bottom() - 40.0 * s;
    }
    if let Some(slot) = requested {
        retire_property_ime(ui.ctx());
        editor.keyboard = Some(slot);
        editor.keyboard_started = ui.ctx().cumulative_frame_nr();
        editor.limit_rejected = false;
        bp.osk.reset_focus();
        bp.osk.sync_target(editor_id(slot), shortcut_property_field(&mut editor.values, slot));
        bp.focus.pause_frame();
    } else if let Some(slot) = editor.keyboard {
        let field_id = editor_id(slot);
        let text = shortcut_property_field(&mut editor.values, slot);
        if let Some(nav) = field_nav {
            let screen = ui.ctx().content_rect();
            let mut close = false;
            let before = text.clone();
            let caret = bp.osk.caret;
            let selected_all = bp.osk.selected_all;
            // Treat the whole visible keyboard action batch as one literal edit;
            // an oversized candidate or paste never silently loses its suffix.
            for action in super::osk::draw_overlay(&mut bp.osk, ui, &f.t, s, screen, f.now, t!("Done"), nav) {
                let result = super::osk::apply_overlay_action(&mut bp.osk, text, action, None, false);
                if result.hide || result.submitted { close = true; break; }
            }
            if *text != before {
                editor.limit_rejected = !keep_property_edit(&mut bp.osk, text, before, caret, selected_all);
            }
            if close {
                retire_property_ime(ui.ctx());
                editor.keyboard = None;
                if editor.field_error.is_some_and(|field| field.slot() == slot
                    && editor.values.validate_text_fields().err() != Some(field)) {
                    editor.field_error = None;
                }
                bp.osk.reset_focus();
                bp.focus.current = Some(field_id);
                bp.focus.by_pointer = false;
                bp.focus.pause_frame();
            }
        }
        ui.ctx().request_repaint();
    }
    if front && bp.page_focus_epoch == editor.page_epoch {
        ui.ctx().data_mut(|d| {
            if let Some(slot) = editor.keyboard {
                let owner = PropertyKeyboard { visit: visit.clone(), epoch: editor.page_epoch,
                    slot, opened: editor.keyboard_started };
                d.insert_temp(keyboard_id, owner);
            }
            d.insert_temp(shortcut_properties_editor_id(), editor);
        });
    }
    y - top + 105.0 * s
}

fn retire_shortcut_properties_to_back(bp: &mut BigPicture, ui: &Ui, back: Id) {
    discard_shortcut_properties(bp, ui.ctx());
    *bp.scroller("page") = Default::default();
    bp.focus.current = Some(back);
    bp.focus.by_pointer = false;
    bp.focus.pause_frame();
    bp.preferred = Some(back);
    ui.ctx().request_repaint();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DetailLeptonStop {
    stop: Option<super::steam_ui::library::ShortcutStop>,
    repaint_after: Option<Duration>,
}

impl DetailLeptonStop {
    const NONE: Self = Self { stop: None, repaint_after: None };

    fn from_snapshot(
        in_game: bool,
        running: bool,
        owner: u64,
        confirmation_wait: Option<(u64, Duration)>,
        ready_target: Option<u64>,
    ) -> Self {
        use super::steam_ui::library::ShortcutStop;
        if in_game || !running || owner == 0 {
            return Self::NONE;
        }
        if let Some((launch_id, wait)) = confirmation_wait {
            if launch_id == 0 {
                return Self::NONE;
            }
            if wait.is_zero() {
                Self { stop: Some(ShortcutStop::Unconfirmed { launch_id }), repaint_after: None }
            } else {
                Self { stop: Some(ShortcutStop::Pending { launch_id }), repaint_after: Some(wait) }
            }
        } else if let Some(launch_id) = ready_target.filter(|id| *id != 0) {
            Self { stop: Some(ShortcutStop::Ready { owner, launch_id }), repaint_after: None }
        } else {
            Self::NONE
        }
    }

    fn ready_target(self, owner: u64) -> Option<u64> {
        match self.stop {
            Some(super::steam_ui::library::ShortcutStop::Ready { owner: current, launch_id })
                if owner != 0 && current == owner && launch_id != 0 => Some(launch_id),
            _ => None,
        }
    }

    fn status_label(self) -> &'static str {
        use super::steam_ui::library::ShortcutStop;
        match self.stop {
            Some(ShortcutStop::Pending { .. }) => t!("Stopping…"),
            Some(ShortcutStop::Unconfirmed { .. }) => t!("Not confirmed"),
            Some(ShortcutStop::Ready { .. }) | None => t!("Running"),
        }
    }
}

fn read_detail_lepton_stop(
    bp: &BigPicture,
    f: &mut Frame,
    owner: u64,
    key: Id,
    running: bool,
) -> DetailLeptonStop {
    if bp.in_game() || !running || owner == 0 || f.app.demo {
        return DetailLeptonStop::NONE;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (confirmation_wait, ready_target) = with_library(f.app, f.actions, |lib, ctx| {
        if active_shortcut_count(lib, ctx.state, owner).is_none() {
            return (None, None);
        }
        if let Some(wait) = lib.lepton_stop_confirmation_wait(key, owner) {
            (Some(wait), None)
        } else {
            (None, lib.lepton_stop_target(key, owner))
        }
    }).unwrap_or((None, None));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (confirmation_wait, ready_target) = {
        let _ = (f, key);
        (None, None)
    };
    DetailLeptonStop::from_snapshot(bp.in_game(), running, owner, confirmation_wait, ready_target)
}

struct ShortcutDetailUi<'a> {
    cover_failure: Option<u64>,
    theme: &'a ui::Theme,
    scale: f32,
    view: Rect,
    pad: f32,
    stick_scroll: f32,
    online: bool,
    scope_open: bool,
}

struct ShortcutDetailRender {
    height: f32,
    action: Option<&'static str>,
    cover_control: Option<(Id, Rect)>,
    clip: Rect,
    ready_stop_launch: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
fn shortcut_detail_button(
    bp: &mut BigPicture,
    ui: &Ui,
    t: &ui::Theme,
    s: f32,
    id: Id,
    at: egui::Pos2,
    icon: &str,
    label: &str,
    kind: Kind,
) -> (Rect, super::focus::Hit) {
    if paint::is_steam_skin_ctx(ui.ctx()) {
        use super::steam_ui::primitives::{SpButtonKind, sp_button};
        let slot_h = 72.0 * s;
        let h = (50.0 * s).max(paint::MIN_HIT_TARGET_PX).min(slot_h);
        let wdt = paint::pill_width(ui, true, label, s);
        let r = Rect::from_min_size(pos2(at.x, at.y + (slot_h - h) * 0.5), vec2(wdt, h));
        let sp_kind = match kind {
            Kind::Danger => SpButtonKind::Danger,
            Kind::Play => SpButtonKind::PlayGreen,
            Kind::Primary => SpButtonKind::InstallBlue,
            Kind::Secondary | Kind::Muted => SpButtonKind::Neutral,
        };
        let hit = sp_button(ui, &mut bp.focus, id, r, ui.clip_rect(), Some(icon), label, sp_kind, None, s);
        return (Rect::from_min_size(at, vec2(wdt, slot_h)), hit);
    }
    let h = 72.0 * s;
    let wdt = paint::pill_width(ui, true, label, s);
    let r = Rect::from_min_size(at, vec2(wdt, h));
    let hit = bp.focus.item(ui, id, r, ui.clip_rect(), super::focus::Place::Page);
    let shown = paint::pill(ui, t, r, Some(icon), label, kind, &hit, s, None);
    if hit.focused {
        bp.focus.ring_around(shown, shown.height() / 2.0);
    }
    (r, hit)
}

#[allow(clippy::too_many_arguments)]
fn draw_shortcut_detail_body(
    bp: &mut BigPicture,
    ui: &mut Ui,
    ui_ctx: ShortcutDetailUi<'_>,
    top: f32,
    mut y: f32,
    visit: &ShortcutVisit,
    stage: &'static str,
    row: &crate::builtin::library::ShortcutRow,
    target: &ResolvedShortcutLaunch,
    properties_source: Option<&ShortcutPropertyDraft>,
    detail_stop: DetailLeptonStop,
) -> ShortcutDetailRender {
    let s = ui_ctx.scale;
    let left = ui_ctx.view.left() + ui_ctx.pad;
    let width = (ui_ctx.view.width() - 2.0 * ui_ctx.pad).max(1.0);
    let p = ui.painter().clone();
    let detail_stop = if bp.in_game() || !row.running {
        DetailLeptonStop::NONE
    } else {
        detail_stop
    };
    if let Some(wait) = detail_stop.repaint_after && !ui.ctx().will_discard() {
        // One deadline repaint, not polling a process or spinning frames.
        ui.ctx().request_repaint_after(wait);
    }
    let ready_stop_launch = (stage == "detail")
        .then(|| detail_stop.ready_target(visit.owner))
        .flatten();
    if stage == "detail" && ready_stop_launch.is_none() {
        let stop_cache = shortcut_action_cache(ui, "stop");
        ui.ctx().data_mut(|d| {
            d.remove::<ShortcutActionHistory<ShortcutLiveStampTarget>>(stop_cache);
        });
    }
    let button_id = |name: &str| visit.detail_control(stage, name);
    let manual_scroll = ui.input(|i| shortcut_manual_scroll(ui_ctx.stick_scroll, i));
    let settled = {
        let scroll = bp.scroller("page");
        !manual_scroll && (scroll.pos - scroll.target).abs() < 0.5
    };
    let mut x = left;
    let mut action = None;
    let mut cover_control = None;
    let clip = ui_ctx.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let mut add = |bp: &mut BigPicture, label: &str, icon: &str, name: &'static str, kind: Kind| {
        let wanted = paint::pill_width(ui, true, label, s);
        if x > left && x + wanted > left + width { x = left; y += 76.0 * s; }
        let id = if name == "stop" {
            ready_stop_launch.map_or_else(|| button_id(name), |launch_id| visit.detail_stop_control(launch_id))
        } else {
            button_id(name)
        };
        let controller_before = bp.focus.controller_press_on(id);
        let at = pos2(x, y);
        let (rect, hit) = shortcut_detail_button(bp, ui, ui_ctx.theme, s, id, at, icon, label, kind);
        x = rect.right() + 12.0 * s;
        let hit_rect = shortcut_button_hit_rect(at, wanted, s, paint::is_steam_skin_ctx(ui.ctx()));
        if name == "cover" {
            cover_control = Some((id, hit_rect));
        }
        let activated = if name != "back" {
            let stamp = ShortcutLiveStamp {
                visit: visit.clone(),
                page_epoch: bp.page_focus_epoch,
                stage,
                action: name,
                control: id,
                online: ui_ctx.online,
                target: (
                    target.clone(),
                    if name == "properties" { properties_source.cloned() } else { None },
                    match name { "stop" => ready_stop_launch, "clear" => ui_ctx.cover_failure, _ => None },
                ),
                name: row.name.clone(),
                cover: row.custom_cover.clone(),
                rect: hit_rect,
                clip,
            };
            visible_shortcut_action(bp, ui, stamp, &hit, controller_before, settled, ui_ctx.scope_open)
        } else {
            hit.activated
        };
        if activated && action.is_none() { action = Some(name); }
    };
    add(bp, t!("Back"), icons::CARET_LEFT, "back", Kind::Secondary);
    match stage {
        "detail" => {
            if !row.running {
                add(bp, t!("Play"), icons::PLAY, "play", Kind::Secondary);
            } else if ready_stop_launch.is_some() {
                add(bp, t!("Stop"), icons::STOP, "stop", Kind::Danger);
            }
            add(bp, t!("Manage"), icons::GEAR, "manage", Kind::Secondary);
        }
        "manage" => {
            add(bp, t!("Properties"), icons::GEAR, "properties", Kind::Secondary);
            if !row.running {
                add(bp, t!("Custom cover"), icons::CAMERA, "cover", Kind::Secondary);
                if row.custom_cover.is_some() || ui_ctx.cover_failure.is_some() {
                    add(bp, t!("Clear"), icons::X, "clear", Kind::Secondary);
                }
            }
        }
        _ => {}
    }
    drop(add);
    if bp.focus.current.is_none_or(|id| !bp.focus.exists(id)) {
        bp.preferred = Some(button_id("back"));
    }
    y += 92.0 * s;
    {
        let rect = Rect::from_min_size(pos2(left, y), vec2((220.0 * s).min(width), (330.0 * s).min(width * 1.5)));
        if !row.custom_cover.as_deref().is_some_and(|uri| ui::widgets::paint_contain(ui, rect, uri, egui::Align2::CENTER_CENTER)) {
            ui.painter().rect_filled(rect, paint::radius(4.0 * s), SpPalette::GREYNEUTRAL_6);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icons::CONTROLLER,
                ui::widgets::font(32.0 * s), SpPalette::LABEL_SUBTEXT);
        }
        y = rect.bottom() + 22.0 * s;
        if ui_ctx.cover_failure.is_some() {
            let reason = paint::wrapped(&p, pos2(left, y), t!("Could not read the selected image"),
                ui::widgets::font(18.0 * s), ui_ctx.theme.text_dim, width, 3);
            y = reason.bottom() + 16.0 * s;
        }
        if row.running {
            let status = detail_stop.status_label();
            let r = paint::wrapped(&p, pos2(left, y), status, ui::widgets::font(18.0 * s), ui_ctx.theme.text_dim, width, 2);
            y = r.bottom() + 16.0 * s;
        }
    }
    ShortcutDetailRender {
        height: y - top + 40.0 * s,
        action,
        cover_control,
        clip,
        ready_stop_launch,
    }
}

pub(super) fn shortcut_detail_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, arg: Option<&str>) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let mut y = top + 20.0 * s;
    let Some((visit, stage, (row, target, cover_failure))) = sample_shortcut_visit(bp, ui, f, arg) else {
        // A detached or replaced row leaves only a route-local Back action.
        let active = shortcut_detail_active_pass(bp, ui, arg);
        if active {
            let key = keyboard_key(ui.ctx());
            ui.ctx().data_mut(|d| d.remove::<PropertyKeyboard>(key));
        }
        let back_id = Id::unique(("bp-shortcut-unavailable-back", arg));
        let (_, back) = button(bp, ui, f, back_id, pos2(left, y),
            0.0, Some(icons::CARET_LEFT), t!("Back"), Kind::Secondary, None);
        if active {
            bp.preferred = Some(back_id);
            if back.activated && detail_input_allowed(bp, ui, f) && bp.shortcut_picker.is_none()
                && bp.game_gear_menu.is_none() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            {
                bp.back(f.now);
            }
        }
        y += 70.0 * s;
        let properties = ui.ctx().data(|d| d.get_temp::<LiveShortcutVisit>(shortcut_visit_id()))
            .is_some_and(|bound| bound.visit.stage(arg) == Some("properties"));
        let hint = if properties { REOPEN_SHORTCUT_PROPERTIES } else { "" };
        empty(bp, ui, f, y, icons::CONTROLLER, t!("No matching games"), hint, None);
        return y - top + 320.0 * s;
    };
    if bp.shortcut_picker.is_some() {
        return picker(bp, ui, f, top);
    }
    let p = ui.painter().clone();
    let r = paint::wrapped(&p, pos2(left, y), &row.name,
        ui::widgets::font_bold(36.0 * s), f.t.text, width, 2);
    y = r.bottom() + 14.0 * s;
    let name = match stage { "manage" => t!("Manage"), "properties" => t!("Properties"), _ => t!("Non-Steam") };
    let r = paint::wrapped(&p, pos2(left, y), name, ui::widgets::font(18.0 * s), f.t.text_dim, width, 1);
    y = r.bottom() + 24.0 * s;
    if stage == "properties" {
        return shortcut_properties_page(bp, ui, f, top, y, visit, &row);
    }
    let properties_source = (stage == "manage").then(|| read_shortcut_property_source(f, &visit)).flatten();
    let detail_stop = read_detail_lepton_stop(bp, f, visit.owner, row.key, row.running);
    let scope_open = shortcut_action_scope_open(bp, ui, f, &visit, stage);
    let rendered = draw_shortcut_detail_body(
        bp,
        ui,
        ShortcutDetailUi {
            cover_failure,
            theme: &f.t,
            scale: s,
            view: f.view,
            pad: f.pad,
            stick_scroll: f.stick_scroll,
            online: f.app.state.online(),
            scope_open,
        },
        top,
        y,
        &visit,
        stage,
        &row,
        &target,
        properties_source.as_ref(),
        detail_stop,
    );
    let button_id = |name: &str| visit.detail_control(stage, name);
    if let Some(action) = rendered.action && shortcut_action_scope_open(bp, ui, f, &visit, stage) {
        if action == "back" {
            bp.back(f.now);
        } else if let Some((checked_visit, checked_stage, (fresh, fresh_target, fresh_failure))) =
            sample_shortcut_visit(bp, ui, f, arg)
            && checked_visit == visit && checked_stage == stage && fresh.key == row.key
            && fresh.name == row.name && fresh.custom_cover == row.custom_cover && fresh_target == target
        {
            match action {
                "play" if !fresh.running => launch_shortcut(bp, ui, f, &fresh),
                "stop" if checked_stage == "detail" && fresh.running && !bp.in_game() => {
                    if let Some(launch_id) = rendered.ready_stop_launch {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        stop_lepton(bp, ui, f, fresh.key, checked_visit.owner, launch_id);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let _ = launch_id;
                        bp.focus.current = Some(button_id("back"));
                        bp.focus.by_pointer = false;
                        bp.focus.pause_frame();
                    }
                }
                "manage" => {
                    bp.focus.current = Some(button_id(action));
                    bp.open(visit.route(action), f.now);
                },
                "properties" => {
                    let expected = read_shortcut_property_source(f, &visit);
                    if expected != properties_source {
                        f.actions.push(Action::Toast(REOPEN_SHORTCUT_PROPERTIES.into()));
                        ui.ctx().request_repaint();
                    } else {
                        bp.focus.current = Some(button_id(action));
                        let route = visit.route(action);
                        bp.open(route.clone(), f.now);
                        if bp.page() == route {
                            arm_shortcut_properties(bp, ui.ctx(), visit.clone(), expected);
                        }
                    }
                },
                "cover" if !fresh.running => {
                    let scroll = *bp.scroller("page");
                    let parent = ShortcutCoverParent {
                        ctx: ui.ctx().clone(), visit: visit.clone(), page_epoch: bp.page_focus_epoch,
                        scroll_pos: scroll.pos, scroll_target: scroll.target,
                    };
                    if open_cover_browser(bp, ui, f, &fresh)
                        && let Some(browser) = bp.shortcut_picker.as_mut().and_then(|picker| picker.cover_browser.as_mut())
                    {
                        browser.manage_parent = Some(parent);
                        bp.focus.pause_frame();
                    }
                }
                "clear" if !fresh.running && fresh_failure == cover_failure
                    && (fresh.custom_cover.is_some() || fresh_failure.is_some()) => {
                    let receipt = commit_shortcut_cover_clear(f, fresh.key, fresh_failure);
                    focus_after_manage_cover_clear(bp, ui, rendered.cover_control, rendered.clip, receipt);
                }
                _ => {}
            }
        }
    }
    rendered.height
}


fn shortcut_error(error: &str) -> String {
    crate::builtin::library::format_shortcut_error(error)
}

/// Timestamp of an observed native launch, not Steam playtime. A missing map
/// entry is unknown. Unrecorded means only that the local history has no fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NonSteamLaunchHistory {
    Unrecorded,
    LastLaunch(u64),
}

pub(crate) fn nonsteam_launch_history(
    f: &mut Frame<'_>,
    ctx: &egui::Context,
    rows: &[crate::builtin::library::ShortcutRow],
) -> std::collections::HashMap<Id, NonSteamLaunchHistory> {
    #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
    { native_launch_history::project(f, ctx, rows) }
    #[cfg(not(all(not(test), target_os = "linux", target_arch = "aarch64")))]
    { let _ = (f, ctx, rows); std::collections::HashMap::new() }
}

#[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
mod native_launch_history {
    use super::*;
    use crate::builtin::library::{
        ShortcutRow, shortcut_launch_history::{REVISION, definition, entities, now, root},
    };
    use local::shortcuts::launch_history::Book;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex, atomic::Ordering};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) struct Scope { owner: u64, login: u64, launch_epoch: u64 }

    impl Scope {
        fn matches(self, state: &client::State) -> bool {
            self.owner != 0 && state.steam_id == self.owner && self.launch_epoch != 0
                && self.launch_epoch == state.launch_epoch && state.account != "demo"
                && matches!(state.phase, client::state::Phase::LoggedIn)
        }
    }

    pub(super) fn scope(f: &Frame<'_>) -> Option<Scope> {
        if f.app.demo || f.app.exiting { return None; }
        let scope = Scope { owner: super::super::identity::viewer(&f.app.state)?,
            login: f.app.qam_identity_epochs().0, launch_epoch: f.app.state.launch_epoch };
        scope.matches(&f.app.state).then_some(scope)
    }

    #[derive(Clone)]
    struct HistoryRead {
        scope: Scope,
        revision: u64,
        result: Arc<Mutex<Option<Arc<Book>>>>,
    }

    fn snapshot(f: &Frame<'_>, ctx: &egui::Context, scope: Scope) -> Option<Arc<Book>> {
        let id = Id::new("nonsteam-account-launch-readout");
        let revision = REVISION.load(Ordering::Acquire);
        let state = ctx.data(|d| d.get_temp::<HistoryRead>(id))
            .filter(|entry| entry.scope == scope && entry.revision == revision)
            .or_else(|| {
                let root = root()?;
                let result = Arc::new(Mutex::new(None));
                let worker = Arc::clone(&result);
                let ui = ctx.clone();
                ctx.data_mut(|d| d.insert_temp(id, HistoryRead { scope, revision, result: Arc::clone(&result) }));
                f.app._rt.spawn_blocking(move || {
                    let value = Book::read(&root, scope.owner).ok().map(Arc::new);
                    if let Ok(mut dest) = worker.lock() { *dest = value; }
                    ui.request_repaint();
                });
                Some(HistoryRead { scope, revision, result })
            })?;
        let book = state.result.try_lock().ok()?.clone();
        book
    }

    pub(super) fn project(f: &mut Frame<'_>, ctx: &egui::Context, rows: &[ShortcutRow])
        -> HashMap<Id, NonSteamLaunchHistory> {
        let mut output = HashMap::new();
        let (Some(scope), Some(now)) = (scope(f), now()) else { return output };
        let Some(book) = snapshot(f, ctx, scope) else { return output };
        let mut seen = HashSet::new();
        let duplicates: HashSet<_> = rows.iter().filter_map(|row| (!seen.insert(row.key)).then_some(row.key)).collect();
        with_library(f.app, f.actions, |lib, cx| {
            if active_shortcut_count(lib, cx.state, scope.owner).is_none() || !scope.matches(cx.state) { return; }
            let current = entities(lib, scope.owner);
            for row in rows.iter().filter(|r| !duplicates.contains(&r.key)) {
                let Some(entity) = current.get(&row.key) else { continue };
                let fact = if book.has_entry(&entity.id) {
                    let Some(version) = definition(lib, row.key, entity) else { continue };
                    match book.last_launch(&entity.id, &version) {
                        Some(unix) if unix <= now => NonSteamLaunchHistory::LastLaunch(unix),
                        Some(_) => continue, // Clock rollback: don't render a future launch.
                        None => NonSteamLaunchHistory::Unrecorded,
                    }
                } else {
                    NonSteamLaunchHistory::Unrecorded
                };
                output.insert(row.key, fact);
            }
        });
        if self::scope(f) != Some(scope) { output.clear(); }
        output
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w35_private_shortcut_history_reopen_account_isolation_and_no_corrupt_overwrite() {
    use local::shortcuts::launch_history::{Book, Identity, Source};
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let id = Identity::new(Source::UserImport, 5, "a".repeat(64)).unwrap();
    Book::record_confirmed(dir.path(), 7, id.clone(), [1; 32], 123).unwrap();
    assert_eq!(Book::read(dir.path(), 7).unwrap().last_launch(&id, &[1; 32]), Some(123));
    assert_eq!(Book::read(dir.path(), 8).unwrap().last_launch(&id, &[1; 32]), None);
    let file = dir.path().join("nonsteam-launch-v1-0000000000000007.json");
    std::fs::write(&file, b"invalid history").unwrap();
    assert!(Book::record_confirmed(dir.path(), 7, id, [1; 32], 124).is_err());
    assert_eq!(std::fs::read(file).unwrap(), b"invalid history");
}

/// Launch (or resume) an imported non-Steam shortcut row, reusing the exact
/// in-game/running guards and toast error formatting shared with AuroraDefault.
pub(crate) fn launch_shortcut(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    row: &crate::builtin::library::ShortcutRow,
) {
    let viewer = if f.app.demo {
        0
    } else {
        super::identity::viewer(&f.app.state).unwrap_or(0)
    };
    if bp.in_game() {
        if row.running {
            bp.leave(ui.ctx());
        } else {
            bp.open_menu(f.now);
        }
    } else if !row.running && viewer != 0 {
        with_library(f.app, f.actions, |lib, ctx| {
            if active_shortcut_count(lib, ctx.state, viewer).is_none() { return; }
            // Ok may only mean the prefix prompt opened. History is admitted by
            // the central native child registration, including delayed confirmation.
            if let Err(error) = lib.request_shortcut(row.key, ui.ctx(), ctx) {
                tracing::warn!("Big Picture shortcut launch failed");
                ctx.toast(shortcut_error(&error));
            }
        });
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn lepton_stop_route_allowed(
    bp: &BigPicture,
    ctx: &egui::Context,
    viewer: Option<u64>,
    login: u64,
    launch_epoch: u64,
    demo: bool,
    key: Id,
    owner: u64,
) -> bool {
    use super::steam_ui::library::{CollectionKey, LibraryTab};
    if demo || owner == 0 || viewer != Some(owner) {
        return false;
    }
    match bp.page() {
        Page::Tab(Tab::Library) => match bp.steam_library_tab {
            LibraryTab::NonSteam => bp.steam_library_collection.is_none(),
            LibraryTab::Collections => matches!(
                bp.steam_library_collection.as_ref(),
                Some((CollectionKey::LocalGroup { owner: current, .. }, _)) if *current == owner
            ),
            _ => false,
        },
        Page::Embedded(route, Some(arg)) if route == DETAIL_ROUTE => {
            ctx.data(|d| d.get_temp::<LiveShortcutVisit>(shortcut_visit_id())).is_some_and(|bound| {
                bound.target.is_some()
                    && bound.visit.owner == owner
                    && bound.visit.key == key
                    && bound.visit.login == login
                    && bound.visit.launch_epoch == launch_epoch
                    && bound.visit.stage(Some(arg.as_str())) == Some("detail")
            })
        }
        _ => false,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn lepton_stop_allowed(
    bp: &BigPicture,
    ui: &Ui,
    viewer: Option<u64>,
    login: u64,
    launch_epoch: u64,
    demo: bool,
    exiting: bool,
    key: Id,
    owner: u64,
    launch_id: u64,
) -> bool {
    launch_id != 0
        && !demo
        && !exiting
        && bp.active
        && !bp.in_game()
        && accepts_input(bp, ui)
        && !ui.ctx().will_discard()
        && !bp.pin_modal_open()
        && !bp.is_lock_screen_active()
        && !bp.osk_open()
        && bp.library_filter_drawer.is_none()
        && bp.shortcut_picker.is_none()
        && bp.game_gear_menu.is_none()
        && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()
        && lepton_stop_route_allowed(bp, ui.ctx(), viewer, login, launch_epoch, demo, key, owner)
}

/// A delayed activation must never follow a row index to a new owner or launch.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn stop_lepton(bp: &BigPicture, ui: &Ui, f: &mut Frame, key: egui::Id, owner: u64, launch_id: u64) {
    if !lepton_stop_allowed(
        bp,
        ui,
        super::identity::viewer(&f.app.state),
        f.app.qam_identity_epochs().0,
        f.app.state.launch_epoch,
        f.app.demo,
        f.app.exiting,
        key,
        owner,
        launch_id,
    ) {
        return;
    }
    with_library(f.app, f.actions, |lib, ctx| {
        if active_shortcut_count(lib, ctx.state, owner).is_none()
            || lib.lepton_stop_target(key, owner) != Some(launch_id)
        {
            return;
        }
        if let Err(error) = lib.request_lepton_stop(key, owner, launch_id) {
            ctx.toast(error);
        }
    });
    ui.ctx().request_repaint();
}

/// Open the custom-cover file browser for a non-Steam shortcut row.
pub(crate) fn open_cover_browser(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    row: &crate::builtin::library::ShortcutRow,
) -> bool {
    let viewer = if f.app.demo {
        0
    } else {
        super::identity::viewer(&f.app.state).unwrap_or(0)
    };
    if bp.in_game() || viewer == 0 {
        return false;
    }
    let Some(expected) = with_library(f.app, f.actions, |lib, ctx| {
        active_shortcut_count(lib, ctx.state, viewer)?;
        lib.shortcut_property_draft(viewer, row.key)
    }).flatten() else { return false };
    let mut picker = Picker::cover_browser(viewer, row.key, row.name.clone(),
        std::mem::take(&mut bp.library_query));
    if let Some(browser) = &mut picker.cover_browser { browser.expected = Some(expected); }
    picker.write_session = Some(picker_session(f));
    bp.shortcut_picker = Some(picker);
    bp.library_search_open = false;
    bp.focus.current = None;
    *bp.scroller("page") = Default::default();
    ui.ctx().request_repaint();
    true
}

/// Clear a custom cover from an imported non-Steam shortcut row.
pub(crate) fn clear_shortcut_cover(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, key: Id) {
    if commit_shortcut_cover_clear(f, key, None).is_some() {
        // This entry is invoked from the Library: its card still exists on clear.
        bp.focus.current = Some(key);
        ui.ctx().request_repaint();
    }
}

fn commit_shortcut_cover_clear(f: &mut Frame, key: Id, expected_failure: Option<u64>) -> Option<bool> {
    let owner = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo)?;
    Some(with_library(f.app, f.actions, |lib, ctx| {
        if active_shortcut_count(lib, ctx.state, owner).is_none() { return false; }
        let Some(result) = guarded_shortcut_cover_clear(lib, ctx, key, expected_failure) else { return false; };
        match result {
            Ok(_) => {
                ctx.toast(t!("Custom cover cleared."));
                true
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed to clear shortcut custom cover");
                ctx.toast(crate::builtin::library::format_generic_io_error(err));
                false
            }
        }
    }).unwrap_or(false))
}

fn guarded_shortcut_cover_clear(lib: &mut crate::builtin::library::Library, ctx: &extensions::Ctx,
    key: Id, expected_failure: Option<u64>) -> Option<Result<Option<String>, &'static str>>
{
    if let Some(stamp) = expected_failure {
        let (rows, current) = lib.shortcut_rows_for_detail(ctx, key);
        if current != Some(stamp) || !unique_shortcut_row(rows, key)
            .is_some_and(|row| !row.running && row.custom_cover.is_none()) { return None; }
    }
    Some(apply_cover_update(lib, key, None))
}

fn focus_after_manage_cover_clear(
    bp: &mut BigPicture, ui: &Ui, cover: Option<(Id, Rect)>, clip: Rect, receipt: Option<bool>,
) {
    // A failed clear leaves the Clear control in this view. On success it
    // disappears; the adjacent cover action is registered for this same visit.
    if let (Some((id, rect)), Some(true)) = (cover, receipt) {
        reveal_picker_control(bp, ui, id, rect, clip);
    }
}

pub(super) fn games(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    top: f32,
    mut y: f32,
    rows: Vec<crate::builtin::library::ShortcutRow>,
    no_games: bool,
) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let viewer = if f.app.demo { 0 } else { super::identity::viewer(&f.app.state).unwrap_or(0) };
    let frame_nr = ui.ctx().cumulative_frame_nr();
    let pending = ui.ctx().data_mut(|d| {
        let pending = d.get_temp::<Imported>(result_id());
        if pending.is_some() {
            d.remove::<Imported>(result_id());
        }
        pending
    });
    let pending_for_viewer = pending.filter(|p| p.belongs_to(viewer, frame_nr));
    let target = pending_for_viewer.and_then(|p| p.target(viewer, frame_nr, &rows));
    bp.preferred = Some(target.or_else(|| rows.first().map(|row| row.key)).unwrap_or_else(|| {
        if bp.library_query.is_empty() { import_id() } else { Id::unique("bp-lib-clear") }
    }));

    if rows.is_empty() {
        let (title, body) = if no_games {
            (t!("No non-Steam games yet"), t!("Choose which shortcuts to import from Steam."))
        } else {
            (t!("No matching games"), t!("Try clearing the search filter."))
        };
        empty(bp, ui, f, y, icons::CONTROLLER, title, body, None);
        return y - top + 350.0 * s;
    }
    let jump = page_target(bp, f, 1, 86.0 * s, rows.iter().map(|row| row.key));
    for row in rows {
        let has_cover = row.custom_cover.is_some();
        let cover_label = if has_cover { t!("Change cover") } else { t!("Custom cover") };
        let cover_w = paint::pill_width(ui, false, cover_label, s);
        let clear_w = if has_cover { paint::pill_width(ui, false, t!("Clear"), s) } else { 0.0 };
        let btn_gap = 10.0 * s;
        let actions_w = if !bp.in_game() && viewer != 0 {
            cover_w + btn_gap + if has_cover { clear_w + btn_gap } else { 0.0 }
        } else {
            0.0
        };
        let row_w = (width - actions_w).max(260.0 * s);
        let rect = Rect::from_min_size(pos2(left, y), vec2(row_w, 76.0 * s));
        let (icon, status) = match (bp.in_game(), row.running) {
            (true, true) => (icons::PLAY, t!("Return to game")),
            (true, false) => (icons::LIST, t!("Current game menu")),
            (false, true) => (icons::CONTROLLER, t!("Running")),
            (false, false) => (icons::LIST, t!("Details")),
        };
        let clicked = shortcut_game_hit(bp, ui, f, row.key, rect, icon, row.custom_cover.as_deref(), &row.name, status);
        let mut pick_cover = false;
        let mut clear_cover = false;
        if !bp.in_game() && viewer != 0 {
            let mut bx = rect.right() + btn_gap;
            if f.is_steam_skin() {
                let bh = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
                let by = rect.center().y - bh * 0.5;
                let cover_rect = Rect::from_min_size(pos2(bx, by), vec2(cover_w, bh));
                let hit = zoo::zoo_focus_button(ui, &mut bp.focus, Id::unique(("bp-shortcut-cover", row.key)), cover_rect, ui.clip_rect(), None, cover_label, zoo::ZooButtonState::Idle, false, true, s);
                pick_cover = hit.activated && accepts_input(bp, ui);
                bx = cover_rect.right() + btn_gap;
                if has_cover {
                    let clear_rect = Rect::from_min_size(pos2(bx, by), vec2(clear_w, bh));
                    let clear_hit = zoo::zoo_focus_button(ui, &mut bp.focus, Id::unique(("bp-shortcut-cover-clear", row.key)), clear_rect, ui.clip_rect(), None, t!("Clear"), zoo::ZooButtonState::MutedSecondary, true, true, s);
                    clear_cover = clear_hit.activated && accepts_input(bp, ui);
                }
            } else {
                let by = y + 2.0 * s;
                let (r, hit) = button(bp, ui, f, Id::unique(("bp-shortcut-cover", row.key)), pos2(bx, by), cover_w, None, cover_label, Kind::Secondary, None);
                pick_cover = hit.activated && accepts_input(bp, ui);
                bx = r.right() + btn_gap;
                if has_cover {
                    let (_, clear_hit) = button(bp, ui, f, Id::unique(("bp-shortcut-cover-clear", row.key)), pos2(bx, by), clear_w, None, t!("Clear"), Kind::Muted, None);
                    clear_cover = clear_hit.activated && accepts_input(bp, ui);
                }
            }
        }
        y += 86.0 * s;
        if pending_for_viewer.is_some() {
            continue; // No click-through, including if the imported row was removed.
        }
        // Both skins route writes and launches through the same owner checks.
        if pick_cover {
            if open_cover_browser(bp, ui, f, &row) { return y - top + 30.0 * s; }
        } else if clear_cover {
            clear_shortcut_cover(bp, ui, f, row.key);
        } else if clicked {
            if bp.in_game() { launch_shortcut(bp, ui, f, &row); }
            else { open_shortcut_detail(bp, ui, f, viewer, row.key); }
        }
    }
    if pending_for_viewer.is_some() {
        if target.is_none() {
            bp.preferred = Some(import_id());
        }
        // Focus::end reveals the preferred row, even below the viewport.
        bp.focus.current = None;
        bp.focus.by_pointer = false;
    } else {
        apply_page_target(bp, jump);
    }
    y - top + 30.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn shortcut_refresh_reveals_a_new_download_without_selecting_it() {
        let entry = |id, title: &str| Shortcut {
            app_id: id, name: title.into(), exe: "/example".into(), ..Default::default()
        };
        let old = entry(1, "已有");
        let new = entry(2, "新下载");
        let mut picker = Picker::new(7, vec![(old.clone(), true)], "prior".into());
        picker.entries[0].selected = true;
        let query = Query::new("新下载");
        assert!(picker.refresh(vec![(old.clone(), true), (new.clone(), true)], &query).is_none());
        let revealed = picker.reveal.unwrap();
        assert_eq!(picker.entries[revealed].shortcut.app_id, 2);
        assert!(!picker.entries[revealed].selected);
        assert_eq!(picker.selected().map(|s| s.app_id).collect::<Vec<_>>(), [1]);
        assert_eq!(picker.previous_query, "prior");
        picker.entries[revealed].selected = true;
        // Don't silently turn an explicitly selected batch into a partial one.
        assert!(picker.refresh(vec![(new, true)], &query).is_some());
        assert_eq!(picker.selected().count(), 0);
        assert_eq!(picker.revision, 2);
    }

    #[test]
    fn imported_result_targets_the_new_row_only_for_this_account_and_frame() {
        use crate::builtin::library::ShortcutRow;
        let key = Id::unique("new");
        let old = ShortcutRow { key: Id::unique("old"), name: "同名".into(), running: false, custom_cover: None };
        let new = ShortcutRow { key, name: old.name.clone(), running: false, custom_cover: None };
        let result = Imported { owner: 42, frame: 10, key };
        let rows = [old, new];
        assert_eq!(result.target(42, 11, &rows), Some(key));
        assert_eq!(result.target(42, 11, &rows[..1]), None);
        assert_eq!(result.target(7, 11, &rows), None);
        assert_eq!(result.target(42, 12, &rows), None);
    }

    #[test]
    fn refresh_revokes_selection_when_replacement_artwork_is_invalid() {
        let mut row = Shortcut { name: "Synthetic".into(), app_id: 9, exe: "/example".into(), ..Default::default() };
        let mut picker = Picker::new(7, vec![(row.clone(), true)], String::new());
        picker.entries[0].selected = true;
        row.icon = "bad\0icon".into();
        assert!(picker.refresh(vec![(row, true)], &Query::new("")).is_some());
        assert_eq!(picker.selected().count(), 0);
    }

    #[test]
    fn shortcut_confirmation_rejects_replaced_deleted_and_wrong_account() {
        let make = |id| Shortcut {
            name: "同名".into(), app_id: id, exe: "/fake/运行 程序".into(),
            launch_options: format!("WRAP=1 %command% --profile {id}"), start_dir: "/fake/工作 目录".into(),
            ..Default::default()
        };
        let a = make(1);
        let b = make(2);
        let mut picker = Picker::new(42, vec![(a.clone(), true), (b.clone(), true)], String::new());
        picker.entries[0].selected = true;
        assert!(picker.confirm(7, &[(a.clone(), true)]).is_none());
        assert!(picker.confirm(42, &[(b.clone(), true)]).is_none());
        assert!(picker.confirm(42, &[(a.clone(), false)]).is_none());
        for field in 0..6 {
            let mut edited = a.clone();
            match field {
                0 => edited.exe.push('2'),
                1 => edited.start_dir.push('2'),
                2 => edited.launch_options.push_str(" --updated"),
                3 => edited.app_id += 1,
                4 => edited.hidden = true,
                _ => edited.name.push('2'),
            }
            assert!(picker.confirm(42, &[(edited, true)]).is_none());
        }
        let mut with_icon = a.clone();
        with_icon.icon = "updated".into();
        let picks = picker.confirm(42, &[(b.clone(), true), (with_icon, true)]).unwrap();
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].launch_options, a.launch_options);
        assert_eq!(picks[0].start_dir, a.start_dir);
        picker.entries[1].selected = true;
        assert!(picker.confirm(42, &[(a, true)]).is_none());
    }

    #[test]
    fn mixed_search_selects_only_visible_new_shortcuts() {
        let sample = |name: &str, args: &str| Shortcut { name: name.into(), exe: "/sample".into(), launch_options: args.into(), ..Default::default() };
        let mut picker = Picker::new(
            1,
            vec![
                (sample("星河 Test", "one"), true),
                (sample("星河 Test", "two"), true),
                (sample("星河 Test", "existing"), false),
                (sample("星河", "other"), true),
            ],
            String::new(),
        );
        let query = Query::new("xh TEST");
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&query, true);
        assert_eq!(picker.selected().map(|s| s.launch_options.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        picker.select_visible(&query, false);
        assert_eq!(picker.selected().count(), 0);
    }

    #[test]
    fn shortcuts_require_explicit_selection_and_exclude_existing_games() {
        let shortcut = |name: &str| Shortcut { name: name.into(), exe: "/test".into(), ..Default::default() };
        let mut picker = Picker::new(10, vec![(shortcut("Added"), false), (shortcut("New"), true)], "old".into());
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("added"), true);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("new"), true);
        assert_eq!(picker.selected().count(), 1);
        picker.select_visible(&Query::new(""), false);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new(""), true);
        assert_eq!(picker.selected().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["New"]);
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.shortcut_picker = Some(picker);
        bp.library_query = "filter".into();
        bp.back(0.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert!(bp.shortcut_picker.is_none());
        assert_eq!(bp.library_query, "old");
    }

    #[test]
    fn duplicate_shortcuts_preserve_and_confirm_one_to_one() {
        let make = |name: &str| Shortcut {
            app_id: 9, name: name.into(), exe: "/dup".into(), ..Default::default()
        };
        let a = make("Dup");
        let b = make("Other");

        // Unchanged duplicates keep the exact selected row without a false reset.
        let mut picker = Picker::new(7, vec![(a.clone(), true), (a.clone(), true)], String::new());
        picker.entries[1].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_none());
        assert!(!picker.entries[0].selected && picker.entries[1].selected);

        // Removing another selected shortcut must not implicitly select an unselected duplicate.
        let mut picker = Picker::new(7, vec![(a.clone(), true), (a.clone(), true), (b, true)], String::new());
        picker.entries[0].selected = true;
        picker.entries[2].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_some());
        assert_eq!(picker.selected().count(), 0);

        // Adding a duplicate reveals it without selecting it, and confirm matches 1-to-1.
        let mut picker = Picker::new(7, vec![(a.clone(), true)], String::new());
        picker.entries[0].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_none());
        assert_eq!(picker.selected().count(), 1);
        assert_eq!(picker.reveal, Some(1));
        assert!(picker.entries[0].selected && !picker.entries[1].selected);

        picker.entries[1].selected = true;
        assert!(picker.confirm(7, &[(a.clone(), true)]).is_none());
        assert_eq!(picker.confirm(7, &[(a.clone(), true), (a.clone(), true)]).unwrap().len(), 2);
        picker.review_again(vec![(a.clone(), true), (a, true)], &Query::new(""));
        assert_eq!(picker.selected().count(), 0);
    }

    fn encode_binary_vdf(entries: &[(&str, &str, &str, &str, &str, i32, i32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let push_obj = |buf: &mut Vec<u8>, key: &str| {
            buf.push(0x00);
            buf.extend_from_slice(key.as_bytes());
            buf.push(0x00);
        };
        let push_str = |buf: &mut Vec<u8>, key: &str, val: &str| {
            buf.push(0x01);
            buf.extend_from_slice(key.as_bytes());
            buf.push(0x00);
            buf.extend_from_slice(val.as_bytes());
            buf.push(0x00);
        };
        let push_i32 = |buf: &mut Vec<u8>, key: &str, val: i32| {
            buf.push(0x02);
            buf.extend_from_slice(key.as_bytes());
            buf.push(0x00);
            buf.extend_from_slice(&val.to_le_bytes());
        };
        push_obj(&mut out, "shortcuts");
        for (idx, &(name, exe, start_dir, opts, icon, app_id, hidden)) in entries.iter().enumerate() {
            push_obj(&mut out, &idx.to_string());
            push_i32(&mut out, "appid", app_id);
            push_str(&mut out, "AppName", name);
            push_str(&mut out, "Exe", exe);
            push_str(&mut out, "StartDir", start_dir);
            push_str(&mut out, "icon", icon);
            push_str(&mut out, "LaunchOptions", opts);
            push_i32(&mut out, "IsHidden", hidden);
            out.push(0x08);
        }
        out.push(0x08);
        out.push(0x08);
        out
    }

    #[test]
    fn launch_spec_preserves_chinese_spaces_quotes_working_dir_and_artwork() {
        let base = if cfg!(windows) { r"C:\Games\我的 游戏\花生 'SP'" } else { "/games/我的 游戏/花生 'SP'" };
        let exe_path = PathBuf::from(base).join("空之轨迹 启动器.sh");
        let abs_work = PathBuf::from(base).join("工作 目录");
        let art_path = PathBuf::from(base).join("封面 '高清' 1.png");

        let s = Shortcut {
            name: "空之轨迹".into(),
            exe: format!("\"{}\"", exe_path.display()),
            start_dir: format!("\"{}\"", abs_work.display()),
            launch_options: r#"LANG="zh_CN.UTF-8" WRAP_LABEL='花生 SP' /usr/bin/env %command% --title "空之轨迹 '第一章'" --save '存档 1'"#.into(),
            icon: format!("\"{}\"", art_path.display()),
            hidden: false,
            app_id: 1001,
        };
        let spec = LaunchSpec::from_shortcut(&s).expect("valid shortcut launch spec");
        assert_eq!(spec.exe, exe_path);
        assert_eq!(spec.working_dir, abs_work);
        assert_eq!(spec.env, vec![
            ("LANG".into(), "zh_CN.UTF-8".into()),
            ("WRAP_LABEL".into(), "花生 SP".into()),
        ]);
        assert_eq!(spec.wrapper, vec!["/usr/bin/env".to_string()]);
        assert_eq!(spec.args, vec![
            "--title".to_string(),
            "空之轨迹 '第一章'".to_string(),
            "--save".to_string(),
            "存档 1".to_string(),
        ]);
        assert_eq!(spec.artwork, Some(art_path));

        // Relative StartDir resolves against the executable's directory; empty StartDir falls back to it.
        let mut rel = s.clone();
        rel.start_dir = "data files/花生".into();
        let rel_spec = LaunchSpec::from_shortcut(&rel).unwrap();
        assert_eq!(rel_spec.working_dir, PathBuf::from(base).join("data files/花生"));

        let mut fallback = s.clone();
        fallback.start_dir.clear();
        let fb_spec = LaunchSpec::from_shortcut(&fallback).unwrap();
        assert_eq!(fb_spec.working_dir, PathBuf::from(base));

        // Empty or NUL-injected paths fail closed.
        for bad in [
            Shortcut { exe: "  \"\"  ".into(), ..s.clone() },
            Shortcut { exe: "/games/a\0b".into(), ..s.clone() },
            Shortcut { start_dir: "/games/dir\0x".into(), ..s.clone() },
            Shortcut { icon: "/covers/art\0.png".into(), ..s.clone() },
            Shortcut { launch_options: "--arg\0x".into(), ..s },
        ] {
            assert!(LaunchSpec::from_shortcut(&bad).is_none());
        }
    }

    #[test]
    fn identical_exe_with_different_args_remain_distinct_in_picker_and_library() {
        use crate::builtin::library::{Library, ShortcutRow};

        let shared_exe = "/games/我的 游戏/空之轨迹 '合集'/launcher.sh";
        let fc = Shortcut {
            name: "空之轨迹".into(),
            exe: shared_exe.into(),
            start_dir: "/games/我的 游戏/空之轨迹 FC".into(),
            launch_options: r#"--chapter "空之轨迹 FC" --save 'slot 1'"#.into(),
            icon: "/covers/空之轨迹 'FC' 封面.png".into(),
            hidden: false,
            app_id: 0,
        };
        let sc = Shortcut {
            name: "空之轨迹".into(),
            exe: shared_exe.into(),
            start_dir: "/games/我的 游戏/空之轨迹 SC".into(),
            launch_options: r#"--chapter "空之轨迹 SC" --save 'slot 2'"#.into(),
            icon: "/covers/空之轨迹 'SC' 封面.png".into(),
            hidden: false,
            app_id: 0,
        };
        let mut picker = Picker::new(77, vec![(fc.clone(), true), (sc.clone(), true)], String::new());
        // Labels disambiguate same-name profiles without exposing private launch arguments.
        assert_ne!(picker.entries[0].label, picker.entries[1].label);
        assert!(!picker.entries[0].label.contains("--chapter"));
        assert!(!picker.entries[1].label.contains("--chapter"));
        // Empty selection fails closed on confirm.
        assert!(picker.confirm(77, &[(fc.clone(), true), (sc.clone(), true)]).is_none());

        picker.select_visible(&Query::new("kzgj"), true);
        let picks = picker.confirm(77, &[(fc.clone(), true), (sc.clone(), true)]).unwrap();
        assert_eq!(picks.len(), 2);
        assert_ne!(LaunchSpec::from_shortcut(&picks[0]), LaunchSpec::from_shortcut(&picks[1]));
        assert_eq!(picks[0].icon, "/covers/空之轨迹 'FC' 封面.png");
        assert_eq!(picks[1].icon, "/covers/空之轨迹 'SC' 封面.png");

        let mut lib = Library::default();
        assert_eq!(lib.import_shortcuts(picks), 2);
        assert_eq!(lib.shortcut_count(), 2);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let state = client::State::default();
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let rows: Vec<ShortcutRow> = lib.shortcut_rows(&ctx);
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].key, rows[1].key);

        let mut reverse = lib.shortcut_rows(&ctx); reverse.reverse();
        let facts = disambiguate_and_filter_rows_with_names(reverse, "kzgj");
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0].1, facts[1].1);
        let shown = disambiguate_and_filter_rows(rows, "kzgj");
        assert_eq!(shown.len(), 2);
        for (row, raw) in &facts {
            assert!(row.name.ends_with(raw.as_str()));
            assert_eq!(shown.iter().find(|s| s.key == row.key).unwrap().name, row.name);
            assert_ne!(&row.name, raw);
        }
        assert_ne!(shown[0].name, shown[1].name);
        assert!(shown[0].name.contains("空之轨迹") && shown[1].name.contains("空之轨迹"));
    }

    #[test]
    fn steam_vdf_is_read_only_reimport_preserves_aurora_edits_and_accounts_stay_isolated() {
        use crate::builtin::library::Library;
        use extensions::Extension as _;
        use sha2::{Digest, Sha256};

        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let acct_a: u64 = model::account_to_steam_id(101);
        let acct_b: u64 = model::account_to_steam_id(202);
        let vdf_a = steam_root.join("userdata").join("101").join("config").join("shortcuts.vdf");
        let vdf_b = steam_root.join("userdata").join("202").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vdf_b.parent().unwrap()).unwrap();

        let bytes_a = encode_binary_vdf(&[
            (
                "花生",
                r#""/games/我的 游戏/花生 'SP'/run.sh""#,
                r#""/games/我的 游戏/花生 'SP'""#,
                r#"LANG="zh_CN.UTF-8" %command% --profile "花生 '主线'""#,
                r#""/covers/花生 '封面'.png""#,
                1001,
                0,
            ),
            (
                "空之轨迹",
                r#""/games/我的 游戏/花生 'SP'/run.sh""#,
                r#""/games/我的 游戏/空之轨迹""#,
                r#"--profile "空之轨迹 SC" --save 'slot 2'"#,
                r#""/covers/空之轨迹 封面.png""#,
                1002,
                0,
            ),
        ]);
        let bytes_b = encode_binary_vdf(&[(
            "Account B Only",
            r#""/games/b/game.sh""#,
            r#""/games/b""#,
            "--b-only",
            r#""/covers/b.png""#,
            2001,
            0,
        )]);
        std::fs::write(&vdf_a, &bytes_a).unwrap();
        std::fs::write(&vdf_b, &bytes_b).unwrap();
        let modified_a = std::fs::metadata(&vdf_a).unwrap().modified().unwrap();
        let modified_b = std::fs::metadata(&vdf_b).unwrap().modified().unwrap();
        let hash_a_before: Vec<u8> = Sha256::digest(&bytes_a).to_vec();
        let hash_b_before: Vec<u8> = Sha256::digest(&bytes_b).to_vec();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState { steam_root, ..Default::default() };
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut lib = Library::default();

        // Sign into Account A: only Account A's shortcuts.vdf is read.
        let mut state_a = client::State::default();
        let login_a = client::Event::LoggedIn { steam_id: acct_a, account: "acct_a".into() };
        state_a.apply(&login_a);
        {
            let mut ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&login_a, &mut ctx);
            let list_a = lib.steam_shortcuts(&ctx);
            assert_eq!(list_a.len(), 2);
            assert!(list_a.iter().all(|(_, is_new)| *is_new));
            assert!(list_a.iter().all(|(s, _)| s.name != "Account B Only"));

            let mut picker_a = Picker::new(acct_a, list_a.clone(), String::new());
            picker_a.select_visible(&Query::new(""), true);
            // Cross-account confirm is rejected fail-closed.
            assert!(picker_a.confirm(acct_b, &list_a).is_none());
            let picks = picker_a.confirm(acct_a, &list_a).unwrap();
            assert_eq!(lib.import_shortcuts(picks), 2);
            assert_eq!(lib.shortcut_count(), 2);

            // Re-importing (even if Steam's title/start_dir/icon changed) never overwrites Aurora's local record.
            let mut edited_json: serde_json::Value = serde_json::from_str(&lib.save().unwrap()).unwrap();
            let custom = edited_json["custom"].as_array_mut().unwrap();
            let peanut = custom.iter_mut().find(|v| v["steam_app_id"] == 1001).unwrap();
            peanut["name"] = serde_json::Value::String("花生（Aurora自定义）".into());
            lib.load(&edited_json.to_string());
            let after_edit = lib.steam_shortcuts(&ctx);
            assert!(after_edit.iter().all(|(_, is_new)| !*is_new));
            let mut renamed_in_steam = after_edit.iter().find(|(s, _)| s.app_id == 1001).unwrap().0.clone();
            renamed_in_steam.name = "Steam Overwrite Attempt".into();
            renamed_in_steam.start_dir = "/mutated/dir".into();
            renamed_in_steam.icon = "/mutated/cover.png".into();
            assert_eq!(lib.import_shortcuts(vec![renamed_in_steam]), 0);
            let rows_after = lib.shortcut_rows(&ctx);
            assert!(rows_after.iter().any(|r| r.name == "花生（Aurora自定义）"));
            assert!(!rows_after.iter().any(|r| r.name == "Steam Overwrite Attempt"));

            // Removing a shortcut removes only Aurora's local record, never mutating shortcuts.vdf.
            let mut removed_json: serde_json::Value = serde_json::from_str(&lib.save().unwrap()).unwrap();
            removed_json["custom"].as_array_mut().unwrap().retain(|v| v["steam_app_id"] != 1001);
            lib.load(&removed_json.to_string());
            assert_eq!(lib.shortcut_count(), 1);
            let after_remove = lib.steam_shortcuts(&ctx);
            assert_eq!(after_remove.iter().filter(|(_, is_new)| *is_new).count(), 1);
            assert!(after_remove.iter().any(|(s, is_new)| s.app_id == 1001 && *is_new));

            // Account A's Imported focus receipt never leaks to Account B.
            let receipt = Imported { owner: acct_a, frame: 5, key: lib.shortcut_rows(&ctx)[0].key };
            assert!(receipt.belongs_to(acct_a, 6));
            assert!(!receipt.belongs_to(acct_b, 6));
            assert!(!receipt.belongs_to(0, 6));
        }

        // Switch to Account B: reads only Account B's shortcuts.vdf (never Account A's).
        let mut state_b = client::State::default();
        let login_b = client::Event::LoggedIn { steam_id: acct_b, account: "acct_b".into() };
        state_b.apply(&login_b);
        {
            let mut ctx = extensions::Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&login_b, &mut ctx);
            let list_b = lib.steam_shortcuts(&ctx);
            assert_eq!(list_b.len(), 1);
            assert_eq!(list_b[0].0.name, "Account B Only");
            assert_eq!(list_b[0].0.app_id, 2001);
        }

        // Steam's original shortcuts.vdf files remain byte-for-byte & SHA-256 unchanged.
        let disk_a = std::fs::read(&vdf_a).unwrap();
        let disk_b = std::fs::read(&vdf_b).unwrap();
        assert_eq!(disk_a, bytes_a);
        assert_eq!(disk_b, bytes_b);
        assert_eq!(Sha256::digest(&disk_a).as_slice(), hash_a_before.as_slice());
        assert_eq!(Sha256::digest(&disk_b).as_slice(), hash_b_before.as_slice());
        assert_eq!(std::fs::metadata(&vdf_a).unwrap().modified().unwrap(), modified_a);
        assert_eq!(std::fs::metadata(&vdf_b).unwrap().modified().unwrap(), modified_b);
    }

    #[test]
    fn w31_cover_store_is_scoped_even_for_identical_image_content() {
        let root = Path::new("aurora/custom-covers");
        assert_eq!(owner_cover_store(root, 0), None);
        let a = owner_cover_store(root, 101).unwrap();
        let b = owner_cover_store(root, 202).unwrap();
        assert_ne!(a.join("same.png"), b.join("same.png"));
        assert_eq!(owner_cover_store(root, 101).as_ref(), Some(&a));
    }

    #[test]
    fn shortcut_error_maps_known_failures_without_leaking_raw_paths() {
        // A repair hint should distinguish fixing the executable from fixing
        // the start directory; neither error should echo the user's path.
        assert_eq!(shortcut_error(r#"program file unavailable: "/private/启动 'A'/game.exe""#),
            t!("Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library.").to_string());
        assert_eq!(shortcut_error(r#"working directory not found: "/private/启动 'A'/work dir""#),
            t!("Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library.").to_string());
        for (raw, forbidden) in [
            ("program file unavailable: /secret/path/花生", "/secret/path"),
            ("working directory not found: /secret/dir", "/secret/dir"),
            ("couldn't start /secret/bin: permission denied", "/secret/bin"),
            ("couldn't create the Proton prefix: /secret/pfx", "/secret/pfx"),
        ] {
            let msg = shortcut_error(raw);
            assert!(!msg.is_empty());
            assert!(!msg.contains(forbidden), "{msg}");
        }
        assert!(!shortcut_error("Windows games need a Steam install for Proton").is_empty());
        assert!(!shortcut_error("No Proton is installed. Install one in Steam (Library → Tools → Proton).").is_empty());
        assert!(!shortcut_error("no data folder").is_empty());
    }

    #[test]
    fn non_steam_shortcut_roundtrip_preserves_utf8_quotes_cwd_cover_and_isolates_accounts() {
        use crate::builtin::library::Library;
        use extensions::Extension as _;
        use sha2::{Digest, Sha256};

        // Multi-token quoted strings must not be stripped of their outer quotes; nested outer quotes still unwrap.
        assert_eq!(strip_outer_quotes(r#""/games/a" --flag "b""#), r#""/games/a" --flag "b""#);
        assert_eq!(strip_outer_quotes(r#"""/games/我的 游戏/花生 'SP'/run.sh"""#), "/games/我的 游戏/花生 'SP'/run.sh");

        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let acct_a: u64 = model::account_to_steam_id(301);
        let acct_b: u64 = model::account_to_steam_id(402);
        let vdf_a = steam_root.join("userdata").join("301").join("config").join("shortcuts.vdf");
        let vdf_b = steam_root.join("userdata").join("402").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vdf_b.parent().unwrap()).unwrap();

        let bytes_a = encode_binary_vdf(&[(
            "空之轨迹 'FC'",
            r#""/games/我的 游戏/花生 'SP'/启动器.sh" --chapter "空之轨迹 '第一章'""#,
            r#""/games/我的 游戏/花生 'SP'/工作 目录""#,
            r#"LANG="zh_CN.UTF-8" WRAP_TAG='中文 包装' /usr/bin/env %command% --save '存档 1'"#,
            r#""/covers/我的 游戏/空之轨迹 '高清' 封面.png""#,
            7001,
            0,
        )]);
        let bytes_b = encode_binary_vdf(&[(
            "B 账号专属",
            r#""/games/acct b/launch.sh""#,
            r#""/games/acct b/cwd""#,
            r#"--mode "B 'Solo'""#,
            r#""/covers/b 'cover'.png""#,
            8002,
            0,
        )]);
        std::fs::write(&vdf_a, &bytes_a).unwrap();
        std::fs::write(&vdf_b, &bytes_b).unwrap();
        let hash_a = Sha256::digest(&bytes_a).to_vec();
        let hash_b = Sha256::digest(&bytes_b).to_vec();

        // Parse directly from Steam VDF and verify LaunchSpec arg/cwd/cover fidelity.
        let parsed_a = local::shortcuts::load(&steam_root, Some(301));
        assert_eq!(parsed_a.len(), 1);
        let spec_a = LaunchSpec::from_shortcut(&parsed_a[0]).unwrap();
        assert_eq!(spec_a.exe, PathBuf::from("/games/我的 游戏/花生 'SP'/启动器.sh"));
        assert_eq!(spec_a.working_dir, PathBuf::from("/games/我的 游戏/花生 'SP'/工作 目录"));
        assert_eq!(spec_a.env, vec![
            ("LANG".into(), "zh_CN.UTF-8".into()),
            ("WRAP_TAG".into(), "中文 包装".into()),
        ]);
        assert_eq!(spec_a.wrapper, vec!["/usr/bin/env".to_string()]);
        assert_eq!(spec_a.args, vec![
            "--chapter".to_string(),
            "空之轨迹 '第一章'".to_string(),
            "--save".to_string(),
            "存档 1".to_string(),
        ]);
        assert_eq!(spec_a.artwork, Some(PathBuf::from("/covers/我的 游戏/空之轨迹 '高清' 封面.png")));

        // Picker confirm accepts a valid custom cover refresh and rejects NUL-corrupted cover paths.
        let mut picker = Picker::new(acct_a, vec![(parsed_a[0].clone(), true)], "prev-filter".into());
        picker.entries[0].selected = true;
        let mut updated_cover = parsed_a[0].clone();
        updated_cover.icon = "/covers/我的 游戏/自定义 '新封面'.png".into();
        let confirmed = picker.confirm(acct_a, &[(updated_cover.clone(), true)]).unwrap();
        assert_eq!(confirmed.len(), 1);
        assert_eq!(LaunchSpec::from_shortcut(&confirmed[0]).unwrap().artwork, Some(PathBuf::from("/covers/我的 游戏/自定义 '新封面'.png")));

        let mut bad_cover = parsed_a[0].clone();
        bad_cover.icon = "/covers/bad\0cover.png".into();
        assert!(picker.confirm(acct_a, &[(bad_cover, true)]).is_none());
        assert!(picker.confirm(acct_b, &[(updated_cover, true)]).is_none());

        // Import into Aurora's Library, persist atomically, edit/delete locally, and switch accounts.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState { steam_root, ..Default::default() };
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut lib = Library::default();

        let mut state_a = client::State::default();
        let login_a = client::Event::LoggedIn { steam_id: acct_a, account: "acct_a".into() };
        state_a.apply(&login_a);
        {
            let mut ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&login_a, &mut ctx);
            assert_eq!(lib.import_shortcuts(confirmed), 1);
            assert_eq!(lib.shortcut_count(), 1);
        }

        // Persist Aurora store atomically (tmp -> rename) and reload.
        let store_path = tmp.path().join("aurora-shortcuts.json");
        let tmp_path = tmp.path().join("aurora-shortcuts.json.tmp");
        std::fs::write(&tmp_path, lib.save().unwrap()).unwrap();
        std::fs::rename(&tmp_path, &store_path).unwrap();

        let mut reloaded = Library::default();
        reloaded.load(&std::fs::read_to_string(&store_path).unwrap());
        // Signed-out session never leaks Account A's scoped shortcuts.
        assert_eq!(reloaded.shortcut_count(), 0);
        {
            let mut ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            reloaded.on_event(&login_a, &mut ctx);
            assert_eq!(reloaded.shortcut_count(), 1);
        }
        let saved_json: serde_json::Value = serde_json::from_str(&reloaded.save().unwrap()).unwrap();
        assert_eq!(saved_json["custom"][0]["name"], "空之轨迹 'FC'");
        assert_eq!(saved_json["custom"][0]["start_dir"], "/games/我的 游戏/花生 'SP'/工作 目录");
        assert_eq!(
            saved_json["custom"][0]["args"],
            r#"LANG="zh_CN.UTF-8" WRAP_TAG='中文 包装' /usr/bin/env %command% --chapter "空之轨迹 '第一章'" --save '存档 1'"#
        );

        // Switch to Account B: only Account B's shortcuts.vdf is read; Account A's never leak.
        let mut state_b = client::State::default();
        let login_b = client::Event::LoggedIn { steam_id: acct_b, account: "acct_b".into() };
        state_b.apply(&login_b);
        {
            let mut ctx = extensions::Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            // The session switched before the Library's event was applied.
            // Neither the old picker nor a new picker may use the old projection.
            assert_eq!(active_shortcut_count(&reloaded, ctx.state, acct_a), None);
            assert_eq!(active_shortcut_count(&reloaded, ctx.state, acct_b), None);
            reloaded.on_event(&login_b, &mut ctx);
            assert_eq!(active_shortcut_count(&reloaded, ctx.state, acct_a), None);
            assert_eq!(active_shortcut_count(&reloaded, ctx.state, acct_b), Some(0));
            assert_eq!(reloaded.shortcut_count(), 0);
            assert!(reloaded.shortcut_rows(&ctx).is_empty());
            let list_b = reloaded.steam_shortcuts(&ctx);
            assert_eq!(list_b.len(), 1);
            assert_eq!(list_b[0].0.name, "B 账号专属");
            assert_eq!(LaunchSpec::from_shortcut(&list_b[0].0).unwrap().artwork, Some(PathBuf::from("/covers/b 'cover'.png")));
        }

        // Steam's original shortcuts.vdf files remain byte-for-byte & SHA-256 unchanged.
        let disk_a = std::fs::read(&vdf_a).unwrap();
        let disk_b = std::fs::read(&vdf_b).unwrap();
        assert_eq!(disk_a, bytes_a);
        assert_eq!(disk_b, bytes_b);
        assert_eq!(Sha256::digest(&disk_a).as_slice(), hash_a.as_slice());
        assert_eq!(Sha256::digest(&disk_b).as_slice(), hash_b.as_slice());
    }

    #[test]
    fn selective_import_same_exe_different_args_and_idempotent_reimport_preserve_metadata() {
        use crate::builtin::library::Library;
        use extensions::Extension as _;
        use sha2::{Digest, Sha256};

        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let acct: u64 = model::account_to_steam_id(505);
        let vdf_path = steam_root.join("userdata").join("505").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();

        // Three shortcuts: two share the exact same exe with different launch options, plus a third unchecked shortcut.
        let vdf_bytes = encode_binary_vdf(&[
            ("Shared Launcher - Profile A", "\"/opt/emu/runner.sh\"", "\"/opt/emu/\"", "--core snes --rom a.sfc", "\"/covers/a.png\"", 0, 0),
            ("Shared Launcher - Profile B", "\"/opt/emu/runner.sh\"", "\"/opt/emu/\"", "--core gba --rom b.gba", "\"/covers/b.png\"", 0, 0),
            ("Unchecked Game", "\"/opt/other/game.sh\"", "\"/opt/other/\"", "--solo", "\"/covers/c.png\"", 9003, 0),
        ]);
        std::fs::write(&vdf_path, &vdf_bytes).unwrap();
        let vdf_hash = Sha256::digest(&vdf_bytes).to_vec();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState { steam_root, ..Default::default() };
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut lib = Library::default();
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: acct, account: "acct_505".into() };
        state.apply(&login);

        let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.on_event(&login, &mut ctx);
        let discovered = lib.steam_shortcuts(&ctx);
        assert_eq!(discovered.len(), 3);

        // L04.05: Select ONLY Profile A (leave Profile B and Unchecked Game unchecked).
        let mut picker = Picker::new(acct, discovered.clone(), String::new());
        assert_eq!(picker.selected().count(), 0);
        let idx_a = picker.entries.iter().position(|e| e.name == "Shared Launcher - Profile A").unwrap();
        picker.entries[idx_a].selected = true;
        let picks_a = picker.confirm(acct, &discovered).unwrap();
        assert_eq!(picks_a.len(), 1);
        assert_eq!(picks_a[0].name, "Shared Launcher - Profile A");
        assert_eq!(lib.import_shortcuts(picks_a), 1);
        assert_eq!(lib.shortcut_count(), 1);

        // L04.06: Profile B shares the exact same exe & start_dir with different args -> still marked new and distinct.
        let after_a = lib.steam_shortcuts(&ctx);
        let prof_a_state = after_a.iter().find(|(s, _)| s.name == "Shared Launcher - Profile A").unwrap();
        let prof_b_state = after_a.iter().find(|(s, _)| s.name == "Shared Launcher - Profile B").unwrap();
        let unchecked_state = after_a.iter().find(|(s, _)| s.name == "Unchecked Game").unwrap();
        assert!(!prof_a_state.1, "Profile A should be marked already imported");
        assert!(prof_b_state.1, "Profile B with different args must remain distinct and importable");
        assert!(unchecked_state.1, "Unchecked Game must not have been imported");

        // Import Profile B explicitly as well.
        let mut picker2 = Picker::new(acct, after_a.clone(), String::new());
        let idx_b = picker2.entries.iter().position(|e| e.name == "Shared Launcher - Profile B").unwrap();
        picker2.entries[idx_b].selected = true;
        let picks_b = picker2.confirm(acct, &after_a).unwrap();
        assert_eq!(lib.import_shortcuts(picks_b), 1);
        assert_eq!(lib.shortcut_count(), 2);

        // L04.07: Customize cover, tags, and collections metadata in Aurora, then re-import with whitespace-equivalent args.
        let mut saved: serde_json::Value = serde_json::from_str(&lib.save().unwrap()).unwrap();
        let custom = saved["custom"].as_array_mut().unwrap();
        let entry_a = custom.iter_mut().find(|v| v["name"] == "Shared Launcher - Profile A").unwrap();
        entry_a["custom_cover"] = serde_json::json!("/aurora/covers/custom-a.png");
        entry_a["tags"] = serde_json::json!(["Retro", "SNES"]);
        entry_a["collections"] = serde_json::json!(["Favorites", "Handheld"]);
        lib.load(&saved.to_string());

        let mut reimport_a = prof_a_state.0.clone();
        reimport_a.launch_options = "  --core   snes   --rom a.sfc  ".into();
        reimport_a.start_dir = "/opt/emu".into();
        reimport_a.icon = "/steam/overwritten.png".into();
        assert_eq!(lib.import_shortcuts(vec![reimport_a]), 0, "idempotent re-import must not duplicate");
        assert_eq!(lib.shortcut_count(), 2);

        let after_reimport: serde_json::Value = serde_json::from_str(&lib.save().unwrap()).unwrap();
        let persisted_a = after_reimport["custom"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "Shared Launcher - Profile A")
            .unwrap();
        assert_eq!(persisted_a["custom_cover"], "/aurora/covers/custom-a.png");
        assert_eq!(persisted_a["tags"], serde_json::json!(["Retro", "SNES"]));
        assert_eq!(persisted_a["collections"], serde_json::json!(["Favorites", "Handheld"]));

        // Steam's shortcuts.vdf remains byte-identical and SHA-256 unchanged.
        let disk_bytes = std::fs::read(&vdf_path).unwrap();
        assert_eq!(disk_bytes, vdf_bytes);
        assert_eq!(Sha256::digest(&disk_bytes).as_slice(), vdf_hash.as_slice());
    }

    #[test]
    fn m35b_shortcut_cover_receipt_distinguishes_clear_from_publisher_default() {
        use crate::builtin::library::ShortcutPropertyValues;
        let default = ShortcutPropertyValues {
            name: "Synthetic".into(),
            exe: "/synthetic/no-launch".into(),
            ..Default::default()
        };
        let mut inherited = serde_json::to_value(&default).unwrap();
        // Old null and absent fields both meant no override to the old reader.
        inherited["cover"] = serde_json::Value::Null;
        assert_eq!(serde_json::from_value::<ShortcutPropertyValues>(inherited.clone()).unwrap(), default);
        inherited.as_object_mut().unwrap().remove("cover");
        assert_eq!(serde_json::from_value::<ShortcutPropertyValues>(inherited).unwrap(), default);

        let mut receipts = Vec::new();
        for cover in [None, Some(None), Some(Some("/synthetic/owned.png".into()))] {
            let original = ShortcutPropertyValues { cover, ..default.clone() };
            let bytes = serde_json::to_vec(&original).unwrap();
            let readback: ShortcutPropertyValues = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(readback, original, "the atomic writer compares this exact value after replacement");
            assert!(!receipts.contains(&bytes), "distinct cover choices need distinct receipts");
            receipts.push(bytes);
        }
    }

    #[test]
    fn m35p_saved_cover_read_failure_reopen_rename_clear_and_replacement() {
        use crate::builtin::library::{Library, ShortcutRow};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let props = root.join("properties");
        std::fs::create_dir(&props).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&props, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut lib = Library::default();
        let owner = model::account_to_steam_id(3514);
        lib.synthetic_shortcut_cover_owner(owner, root);
        for (id, name, exe) in [(35141, "Before rename", "/synthetic/one"), (35142, "Other", "/synthetic/two")] {
            assert_eq!(lib.import_shortcuts(vec![Shortcut { app_id: id, name: name.into(),
                exe: exe.into(), ..Default::default() }]), 1);
        }
        let key = lib.resolve_shortcut_launch_by_app_id(35141).unwrap().key;
        let other = lib.resolve_shortcut_launch_by_app_id(35142).unwrap().key;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = owner;
        state.account = "synthetic".into();
        state.launch_epoch = 14;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState { steam_root: root.join("steam"), ..Default::default() };
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let cx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);

        let sample = |lib: &mut Library, key, ready: bool, failed: bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let (rows, receipt) = lib.shortcut_rows_for_detail(&cx, key);
                let row = unique_shortcut_row(rows, key).unwrap();
                if lib.synthetic_shortcut_cover_settled(key) && row.custom_cover.is_some() == ready
                    && receipt.is_some() == failed { break (row, receipt); }
                assert!(Instant::now() < deadline, "expected ready={ready}, failed={failed}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        fn has_label(shape: &egui::Shape, label: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text == label,
                egui::Shape::Vec(children) => children.iter().any(|s| has_label(s, label)),
                _ => false,
            }
        }
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        egui_extras::install_image_loaders(&ctx);
        crate::local_art::install(&ctx);
        crate::sized_images::SizedLoader::install(&ctx);
        crate::image_cache::install_bounded_texture_loader(&ctx);
        let mut textures = FrameTextures::default();
        let mut show = |lib: &Library, row: &ShortcutRow, receipt, nonce, stage| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 720.0));
            let target = lib.resolve_shortcut_launch_by_key(row.key).unwrap();
            let visit = ShortcutVisit { owner, key: row.key, nonce, login: 4, launch_epoch: state.launch_epoch };
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                draw_shortcut_detail_body(&mut bp, ui, ShortcutDetailUi { cover_failure: receipt,
                    theme: &theme, scale: 1.0, view: screen, pad: 12.0, stick_scroll: 0.0,
                    online: false, scope_open: false }, 12.0, 20.0, &visit, stage, row, &target, None, DetailLeptonStop::NONE);
            });
            textures.with_frame(&mut out, |_, output| {
                let shown = |label: &str| output.shapes.iter().any(|s| has_label(&s.shape, label));
                assert_eq!(shown(t!("Could not read the selected image")), receipt.is_some());
                assert_eq!(shown(t!("Clear")), stage == "manage" && !row.running
                    && (row.custom_cover.is_some() || receipt.is_some()));
                if row.custom_cover.is_none() { assert!(shown(icons::CONTROLLER), "standard placeholder retained"); }
            });
        };

        let (unset, none) = sample(&mut lib, other, false, false);
        show(&lib, &unset, none, 1, "manage");
        let missing = root.join("m35p-private-choice.png");
        let replacement = root.join("m35p-new-choice.png");
        image::RgbImage::new(4, 5).save(&missing).unwrap();
        image::RgbImage::new(6, 7).save(&replacement).unwrap();
        lib.set_shortcut_cover(key, missing.to_str()).unwrap();
        std::fs::rename(&missing, root.join("parked.png")).unwrap();
        let (old, old_receipt) = sample(&mut lib, key, false, true);
        assert_eq!(old.name, "Before rename");
        show(&lib, &old, old_receipt, 2, "manage");

        let old_draft = lib.shortcut_property_draft(owner, key).unwrap();
        let mut renamed = old_draft.values.clone();
        renamed.name = "After rename".into();
        let new_key = lib.commit_shortcut_properties(&old_draft, renamed).unwrap();
        let (row, receipt) = sample(&mut lib, new_key, false, true);
        assert_eq!(row.name, "After rename");
        assert_ne!(receipt, old_receipt, "rename cannot reuse the old error or clear receipt");
        show(&lib, &row, receipt, 3, "detail");
        show(&lib, &row, receipt, 3, "manage");
        let mut running = row.clone(); running.running = true;
        show(&lib, &running, receipt, 3, "manage");
        assert!(guarded_shortcut_cover_clear(&mut lib, &cx, new_key, old_receipt).is_none());
        assert!(guarded_shortcut_cover_clear(&mut lib, &cx, other, receipt).is_none());
        let saved = lib.shortcut_property_draft(owner, new_key).unwrap();
        assert_eq!(saved.values.cover, old_draft.values.cover, "neither the failure nor a stale action clears storage");

        lib.set_shortcut_cover(new_key, replacement.to_str()).unwrap();
        let (ready, healthy) = sample(&mut lib, new_key, true, false);
        show(&lib, &ready, healthy, 4, "manage");
        assert!(guarded_shortcut_cover_clear(&mut lib, &cx, new_key, receipt).is_none());
        // A new saved selection that corrupts before the first read gets its
        // own receipt. Only the current receipt may exercise the existing clear.
        std::fs::write(&missing, b"corrupt synthetic PNG").unwrap();
        lib.set_shortcut_cover(new_key, missing.to_str()).unwrap();
        let (_, latest) = sample(&mut lib, new_key, false, true);
        assert_ne!(latest, receipt);
        assert!(matches!(guarded_shortcut_cover_clear(&mut lib, &cx, new_key, latest), Some(Ok(None))));
        assert_eq!(lib.shortcut_property_draft(owner, new_key).unwrap().values.cover, Some(None));
        let (cleared, none) = sample(&mut lib, new_key, false, false);
        show(&lib, &cleared, none, 5, "manage");
        assert!(guarded_shortcut_cover_clear(&mut lib, &cx, new_key, latest).is_none());
    }

    // Production native bytes/image/texture loaders, synthetic files only. Neither
    // renderer gets a texture handle, filesystem URL, or picker preview from the test.
    #[test]
    fn m33x_shortcut_cover_native_card_detail_replace_clear_failed_save_and_relogin() {
        use crate::builtin::library::{Library, ShortcutRow};
        use crate::bigpicture::steam_ui::primitives::{sp_capsule_card, SpCapsuleStyle};
        use crate::bigpicture::focus::Hit;
        use egui::{Color32, TextureId};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let property_dir = root.join("properties");
        std::fs::create_dir(&property_dir).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&property_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let a = model::account_to_steam_id(9101);
        let b = model::account_to_steam_id(9102);
        let red = [171, 25, 83];
        let green = [19, 173, 87];
        let blue = [37, 69, 199];
        let palette = [red, green, blue].map(|[r,g,b]| Color32::from_rgb(r,g,b));

        // Select from the same synthetic source path twice; the persisted
        // Aurora leaf follows its bytes, not the source filename or app ID.
        let stage = |owner, rgb: [u8;3]| {
            let picked = root.join("same-source.png");
            image::RgbImage::from_pixel(20, 30, image::Rgb(rgb)).save(&picked).unwrap();
            let store = root.join("custom-covers");
            let dir = owner_cover_store(&store, owner).unwrap();
            let allowed = [std::fs::canonicalize(root).unwrap()];
            let version = CoverSourceVersion::of(&picked.symlink_metadata().unwrap()).unwrap();
            publish_cover_to_aurora_store_in(&picked, &allowed, &dir, Some(version), Some(&store)).unwrap()
        };
        let mut lib = Library::default();
        let select_owner = |lib: &mut Library, owner| {
            lib.synthetic_shortcut_cover_owner(owner, root);
            let app = 31337;
            let _ = lib.import_shortcuts(vec![Shortcut {
                app_id: app, name: "Synthetic cover".into(), exe: "/synthetic/no-launch".into(), ..Default::default()
            }]);
            lib.resolve_shortcut_launch_by_app_id(app).unwrap().key
        };
        let state_for = |owner, epoch| {
            let mut state = client::State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.steam_id = owner;
            state.account = "synthetic".into();
            state.launch_epoch = epoch;
            state
        };
        let rows = |lib: &mut Library, state: &client::State| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let local = local::LocalState { steam_root: root.join("steam"), ..Default::default() };
            let theme = ui::Theme::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let cx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.shortcut_rows(&cx)
        };
        let native = || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            egui_extras::install_image_loaders(&ctx);
            crate::local_art::install(&ctx);
            crate::sized_images::SizedLoader::install(&ctx);
            crate::image_cache::install_bounded_texture_loader(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            (ctx, FrameTextures::default())
        };
        fn walk(shape: &egui::Shape, ids: &mut Vec<TextureId>, brushes: &mut Vec<TextureId>) {
            match shape {
                egui::Shape::Rect(rect) => if let Some(brush) = &rect.brush {
                    ids.push(brush.fill_texture_id); brushes.push(brush.fill_texture_id);
                },
                egui::Shape::Mesh(mesh) => ids.push(mesh.texture_id),
                egui::Shape::Vec(parts) => for part in parts { walk(part, ids, brushes); },
                _ => {}
            }
        }
        let replay = |lib: &mut Library, state: &client::State,
                      native: &mut (egui::Context, FrameTextures), expected: Option<Color32>| {
            let (ctx, textures) = native;
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 720.0));
            let theme = ui::Theme::default();
            let mut bp = BigPicture::default();
            let mut last_uri = None;
            for detail in [false, true] {
                let deadline = Instant::now() + Duration::from_secs(8);
                loop {
                    let mut projected = false;
                    let mut settled = false;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let projected_rows = rows(lib, state);
                        let [row]: &[ShortcutRow] = projected_rows.as_slice() else { return };
                        projected = true;
                        settled = lib.synthetic_shortcut_cover_settled(row.key);
                        last_uri = row.custom_cover.clone();
                        if detail {
                            if let Some(target) = lib.resolve_shortcut_launch_by_key(row.key) {
                                let visit = ShortcutVisit { owner: state.steam_id, key: row.key, nonce: 7,
                                    login: state.launch_epoch, launch_epoch: state.launch_epoch };
                                bp.focus.begin(ui, None, false);
                                let _ = draw_shortcut_detail_body(&mut bp, ui, ShortcutDetailUi {
                                    cover_failure: None, theme: &theme, scale: 1.0, view: screen, pad: 12.0,
                                    stick_scroll: 0.0, online: false, scope_open: false,
                                }, 12.0, 20.0, &visit, "detail", row, &target, None, DetailLeptonStop::NONE);
                            }
                        } else {
                            // Exact card primitive called by both passes of draw_non_steam_grid.
                            let urls: Vec<&str> = row.custom_cover.as_deref().into_iter().collect();
                            sp_capsule_card(ui, Rect::from_min_size(pos2(40.0, 40.0), vec2(120.0, 180.0)),
                                &urls, &Hit { focused: false, glow: 0.0, activated: false, response: None },
                                SpCapsuleStyle::default(), 1.0);
                        }
                    });
                    let seen = textures.with_frame(&mut out, |frame, output| {
                        let mut ids = Vec::new();
                        let mut brushes = Vec::new();
                        for shape in &output.shapes { walk(&shape.shape, &mut ids, &mut brushes); }
                        let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                        let marker = |id| {
                            let image = frame.image(id)?;
                            palette.iter().copied().find(|color| !image.pixels.is_empty()
                                && image.pixels.iter().all(|pixel| pixel == color))
                        };
                        let mut seen = false;
                        for id in ids {
                            if let Some(color) = marker(id) {
                                assert_eq!(Some(color), expected, "retired/foreign pixels on detail={detail}");
                                assert!(meshes.iter().any(|mesh| matches!(&mesh.primitive,
                                    egui::epaint::Primitive::Mesh(m) if m.texture_id == id && !m.indices.is_empty())));
                                if !detail { assert!(brushes.contains(&id), "Library card lost its real texture brush"); }
                                seen = true;
                            }
                        }
                        seen
                    });
                    assert!(projected, "exact synthetic owner/row disappeared");
                    if seen || (expected.is_none() && settled && last_uri.is_none()) { break; }
                    assert!(Instant::now() < deadline, "no matching native pixels: detail={detail}, expected={expected:?}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            last_uri
        };

        let key_a = select_owner(&mut lib, a);
        let first = stage(a, red);
        lib.set_shortcut_cover(key_a, first.to_str()).unwrap();
        let state_a = state_for(a, 31);
        // Context is deliberately created after persistence.
        let mut native_a = native();
        let old = replay(&mut lib, &state_a, &mut native_a, Some(palette[0])).unwrap();
        assert!(!old.contains("same-source") && !old.contains("custom-covers"));
        let second = stage(a, green);
        assert_ne!(first, second);
        let metadata = property_dir.join("shortcut-properties-v1.json");
        let saved = std::fs::read(&metadata).unwrap();
        std::fs::write(&metadata, b"incomplete fixture write").unwrap();
        assert_eq!(lib.set_shortcut_cover(key_a, second.to_str()), Err("Could not save shortcut properties."));
        assert_eq!(std::fs::read(&metadata).unwrap(), b"incomplete fixture write", "failed Save must not overwrite it");
        assert_eq!(replay(&mut lib, &state_a, &mut native_a, Some(palette[0])).as_deref(), Some(old.as_str()));
        std::fs::write(&metadata, &saved).unwrap();
        lib.set_shortcut_cover(key_a, second.to_str()).unwrap();
        assert!(!crate::local_art::is_registered_uri(&old));
        let next = replay(&mut lib, &state_a, &mut native_a, Some(palette[1])).unwrap();
        assert_ne!(next, old);
        let key_b = select_owner(&mut lib, b);
        let state_b = state_for(b, 32);
        assert_eq!(replay(&mut lib, &state_b, &mut native_a, None), None);
        assert!(!crate::local_art::is_registered_uri(&next));
        // Even a saved exact path to A's private hash is never a B capability.
        lib.set_shortcut_cover(key_b, second.to_str()).unwrap();
        assert_eq!(replay(&mut lib, &state_b, &mut native_a, None), None);
        let other = stage(b, blue);
        lib.set_shortcut_cover(key_b, other.to_str()).unwrap();
        let foreign = replay(&mut lib, &state_b, &mut native_a, Some(palette[2])).unwrap();
        assert_eq!(select_owner(&mut lib, a), key_a);
        let again = state_for(a, 33);
        let mut cold = native();
        let fresh = replay(&mut lib, &again, &mut cold, Some(palette[1])).unwrap();
        assert_ne!(fresh, next);
        assert!(!crate::local_art::is_registered_uri(&foreign));
        let before_clear = lib.shortcut_property_draft(a, key_a).unwrap();
        lib.set_shortcut_cover(key_a, None).unwrap();
        assert_eq!(replay(&mut lib, &again, &mut cold, None), None);
        assert!(!crate::local_art::is_registered_uri(&fresh));

        // A late save from the preceding cover must not undo the clear. A new
        // clear of the already cleared row is idempotent, including its receipt.
        let cleared = lib.shortcut_property_draft(a, key_a).unwrap();
        assert_eq!(cleared.values.cover, Some(None));
        let committed = std::fs::read(&metadata).unwrap();
        assert!(lib.commit_shortcut_properties(&before_clear, before_clear.values.clone()).is_err());
        assert_eq!(lib.set_shortcut_cover(key_a, None).unwrap(), None);
        assert_eq!(lib.shortcut_property_draft(a, key_a).unwrap(), cleared);
        assert_eq!(std::fs::read(&metadata).unwrap(), committed);
        assert_eq!(select_owner(&mut lib, b), key_b);
        assert!(replay(&mut lib, &state_for(b, 34), &mut cold, Some(palette[2])).is_some());
        // Consume release frames on both original Contexts with their own persistent caches.
        for (ctx, textures) in [&mut native_a, &mut cold] {
            let mut out = ctx.run_ui(Default::default(), |_| {});
            textures.finish(&mut out);
        }
    }

    #[test]
    fn l05_08_bigpicture_custom_cover_updates_aurora_metadata_without_touching_vdf() {
        use crate::builtin::library::Library;
        use extensions::Extension as _;
        use sha2::{Digest as _, Sha256};

        let tmp = tempfile::tempdir().unwrap();
        let vdf = tmp.path().join("userdata/101/config/shortcuts.vdf");
        std::fs::create_dir_all(vdf.parent().unwrap()).unwrap();
        let bytes = encode_binary_vdf(&[(
            "空之轨迹",
            "\"/games/trails.sh\"",
            "\"/games\"",
            "",
            "",
            7001,
            0,
        )]);
        std::fs::write(&vdf, &bytes).unwrap();
        let vdf_hash = Sha256::digest(&bytes).to_vec();

        let cover1 = tmp.path().join("cover1.png");
        let cover2 = tmp.path().join("cover2.jpg");
        std::fs::write(&cover1, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&cover2, b"\xff\xd8\xff\xe0").unwrap();

        let mut lib = Library::default();
        let imported = local::shortcuts::parse(&bytes);
        assert_eq!(lib.import_shortcuts(imported), 1);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client_handle = client::Client::from_sender(tx);
        let state = client::State::default();
        let local_ctx = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let ctx = extensions::Ctx::new(&state, &local_ctx, &theme, 1.0, &client_handle, &mut registry, &mut actions);

        let rows = lib.shortcut_rows(&ctx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].custom_cover, None);
        let key = rows[0].key;

        // Set cover1
        assert!(apply_cover_update(&mut lib, key, Some(&cover1.to_string_lossy())).is_ok());
        assert!(lib.shortcut_metadata_rows(&ctx)[0].custom_cover.as_deref().is_some_and(|u| u.starts_with("file:///")));

        // Change to cover2
        assert!(apply_cover_update(&mut lib, key, Some(&cover2.to_string_lossy())).is_ok());
        let url2 = lib.shortcut_metadata_rows(&ctx)[0].custom_cover.clone().unwrap();
        assert!(url2.ends_with("cover2.jpg"));

        // Missing file falls back cleanly to None
        std::fs::remove_file(&cover2).unwrap();
        assert_eq!(lib.shortcut_metadata_rows(&ctx)[0].custom_cover, None);

        // Clear cover
        assert_eq!(apply_cover_update(&mut lib, key, None).unwrap(), None);
        assert_eq!(lib.shortcut_metadata_rows(&ctx)[0].custom_cover, None);

        // Save/load preserves Aurora metadata only and never mutates Steam's shortcuts.vdf
        assert!(apply_cover_update(&mut lib, key, Some(&cover1.to_string_lossy())).is_ok());
        let saved = lib.save().unwrap();
        let mut reloaded = Library::default();
        reloaded.load(&saved);
        assert!(reloaded.shortcut_metadata_rows(&ctx)[0].custom_cover.is_some());
        assert_eq!(Sha256::digest(&std::fs::read(&vdf).unwrap()).as_slice(), vdf_hash.as_slice());
    }

    #[test]
    fn w38_program_source_labels_and_hit_ids_do_not_use_catalog_order() {
        let catalog = PathBuf::from("/synthetic/installed");
        let row = |path: &str| ProgramRow::Item(ProgramSource::Installed {
            catalog: catalog.clone(), entry: catalog.join(path),
        });
        let a = row("A 甲.desktop");
        let b = row("B 乙.desktop");
        let same_title = "同名".to_owned();
        let mut rows = vec![(same_title.clone(), b.clone()), (same_title.clone(), a.clone())];
        let display = order_program_rows(&mut rows);
        assert_eq!(rows[0].1, a);
        assert_eq!(rows[1].1, b);
        assert_eq!(display[0].as_ref().unwrap().0, format!("#1 · {same_title}"));
        assert_eq!(display[0].as_ref().unwrap().1, "A 甲.desktop");
        assert_eq!(display[1].as_ref().unwrap().1, "B 乙.desktop");
        assert_ne!(program_entry_id(101, 1, &a), program_entry_id(101, 1, &b));
        assert_ne!(program_entry_id(101, 1, &a), program_entry_id(102, 1, &a));
        assert_ne!(program_entry_id(101, 1, &a), program_entry_id(101, 2, &a));
        rows.reverse();
        assert_eq!(order_program_rows(&mut rows), display);
    }

    #[test]
    fn w38_program_edit_reanchors_only_this_shortcuts_stack() {
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        let old = ShortcutVisit { owner: 7, key: Id::new("old"), nonce: 4, login: 9, launch_epoch: 10 };
        let next = ShortcutVisit { key: Id::new("renamed"), ..old.clone() };
        let unrelated = ShortcutVisit { nonce: 5, ..old.clone() };
        let root = Page::Tab(Tab::Library).key();
        let detail = old.route("detail").key();
        let manage = old.route("manage").key();
        let other = unrelated.route("detail").key();
        bp.stack = vec![old.route("detail"), old.route("manage"), old.route("properties")];
        bp.memory.insert(root.clone(), old.key);
        bp.memory.insert(detail.clone(), old.detail_control("detail", "manage"));
        bp.memory.insert(manage.clone(), old.detail_control("manage", "properties"));
        bp.memory.insert(other.clone(), unrelated.detail_control("detail", "back"));
        let mut scroll = super::super::focus::Scroller::default();
        scroll.pos = 325.0;
        scroll.target = 325.0;
        bp.scroll.insert(format!("{manage}/page"), scroll);

        reanchor_edited_shortcut(&mut bp, &old, &next);

        assert_eq!(bp.stack, [next.route("detail"), next.route("manage"), old.route("properties")]);
        assert_eq!(bp.memory.get(&root), Some(&next.key));
        assert_eq!(bp.memory.get(&next.route("detail").key()), Some(&next.detail_control("detail", "manage")));
        assert_eq!(bp.memory.get(&next.route("manage").key()), Some(&next.detail_control("manage", "properties")));
        assert_eq!(bp.memory.get(&other), Some(&unrelated.detail_control("detail", "back")));
        assert!(!bp.memory.contains_key(&detail));
        assert!(!bp.scroll.contains_key(&format!("{manage}/page")));
        assert_eq!(bp.scroll.get(&format!("{}/page", next.route("manage").key())).unwrap().pos, 325.0);
    }

    #[test]
    fn w52_shortcut_preview_marks_long_inactive_values_without_leaking_across_fields() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let long = "Fixture label — anonymous path ".repeat(12);
        for (left, width, scale) in [(17.0, 200.0, 1.0), (65.0, 88.0, 1.5)] {
            let inner = Rect::from_min_size(pos2(left, 30.0), vec2(width, 35.0));
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(540.0, 240.0))),
                ..Default::default()
            }, |ui| {
                let font = ui::widgets::font(18.0 * scale);
                let color = egui::Color32::WHITE;
                paint_shortcut_property_preview(ui.painter(), inner, &long, font.clone(), color);
                paint_shortcut_property_preview(ui.painter(), inner.translate(vec2(0.0, 40.0)),
                    "Short", font, color);
            });
            // Apply the texture updates before inspecting the layout shapes.
            textures.finish(&mut output);
            let text = |value: &str| output.shapes.iter().find_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if text.galley.job.text == value => Some((entry.clip_rect, text)),
                _ => None,
            }).expect("shortcut field value");
            let (clip, long_shape) = text(&long);
            assert!(long_shape.galley.elided);
            assert_eq!(long_shape.galley.rows.len(), 1);
            assert!(long_shape.galley.size().x <= width + 1.0);
            assert!(clip.min.x >= inner.min.x && clip.max.x <= inner.max.x);
            assert!(!text("Short").1.galley.elided);
        }
    }

    #[test]
    fn w52_shortcut_manage_clear_reveals_its_surviving_control_only_on_success() {
        let visit = ShortcutVisit {
            owner: 7, key: Id::new("library fixture"), nonce: 11, login: 3, launch_epoch: 4,
        };
        let clear = visit.detail_control("manage", "clear");
        let cover = visit.detail_control("manage", "cover");
        let back = visit.detail_control("manage", "back");
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let clip = Rect::from_min_size(pos2(0.0, 110.0), vec2(300.0, 230.0));
            let cover_rect = shortcut_button_hit_rect(pos2(20.0, 52.0), 132.0 * scale, scale, true);
            let mut bp = BigPicture::default();
            bp.focus.current = Some(clear);
            bp.scroller("page").pos = 110.0;
            bp.scroller("page").target = 110.0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for failure in [None, Some(false)] {
                    focus_after_manage_cover_clear(&mut bp, ui, Some((cover, cover_rect)), clip, failure);
                    assert_eq!(bp.focus.current, Some(clear));
                    assert_eq!(bp.scroller("page").target, 110.0);
                }
                focus_after_manage_cover_clear(&mut bp, ui, Some((cover, cover_rect)), clip, Some(true));
                assert_eq!(bp.focus.current, Some(cover));
                assert!(bp.scroller("page").target < 110.0, "wrapped previous row is revealed");
                // Only the surviving Manage controls exist on the next paint.
                bp.focus.begin(ui, None, false);
                bp.focus.item(ui, back, cover_rect.translate(vec2(0.0, -50.0)), clip, super::super::focus::Place::Page);
                bp.focus.item(ui, cover, cover_rect, clip, super::super::focus::Place::Page);
                assert!(!bp.focus.end(&[back], back));
                assert_eq!(bp.focus.current, Some(cover));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_shortcut_cover_breadcrumb_keeps_the_folder_tail_at_narrow_scales() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let parent = PathBuf::from("Fixture").join("SharedLongDirectorySegment".repeat(8)).join("Images");
        let paths = [parent.join("cover-a"), parent.join("cover-b"), PathBuf::from("Fixtures").join("Short")];
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let width = 220.0 - (scale - 1.0) * 90.0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for (path, tail) in paths.iter().zip(["cover-a", "cover-b", "Short"]) {
                    let galley = cover_breadcrumb_galley(ui.painter(), path, width, scale);
                    assert!(galley.job.text.ends_with(tail));
                    assert!(galley.size().x <= width + 1.0);
                    assert_eq!(galley.rows.len(), 1);
                    assert!(!galley.elided);
                    if tail == "Short" {
                        assert_eq!(galley.job.text, path.to_string_lossy());
                    } else {
                        assert!(galley.job.text.starts_with('…'));
                    }
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_shortcut_cover_close_restores_only_the_exact_manage_visit() {
        let visit = ShortcutVisit {
            owner: 7, key: Id::new("fixture"), nonce: 2, login: 3, launch_epoch: 4,
        };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let parent = ShortcutCoverParent {
            ctx: ctx.clone(), visit: visit.clone(), page_epoch: 11, scroll_pos: 42.0, scroll_target: 53.0,
        };
        let picker = || {
            let mut picker = Picker::new(visit.owner, vec![], "old filter".into());
            picker.cover_browser = Some(CoverBrowser {
                target_key: visit.key, target_name: "Synthetic".into(), expected: None,
                manage_parent: Some(parent.clone()), roots: vec![], active_root: 0,
                current_dir: PathBuf::new(), entries: vec![], revision: 0,
            });
            picker
        };
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.stack = vec![visit.route("manage")];
        bp.page_focus_epoch = parent.page_epoch;
        bp.shortcut_picker = Some(picker());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.back(1.0);
            assert!(shortcut_cover_returned_this_frame(ui.ctx()));
        });
        textures.finish(&mut out);
        assert!(!shortcut_cover_returned_this_frame(&ctx));
        assert!(bp.shortcut_picker.is_none());
        assert_eq!(bp.page(), visit.route("manage"));
        assert_eq!(bp.focus.current, Some(visit.detail_control("manage", "cover")));
        assert_eq!(bp.scroller("page").pos, 42.0);
        assert_eq!(bp.scroller("page").target, 53.0);

        for (key, epoch) in [(visit.key, 12), (Id::new("another fixture"), 11)] {
            let fresh = ShortcutVisit { key, ..visit.clone() };
            bp.stack = vec![fresh.route("manage")];
            bp.page_focus_epoch = epoch;
            bp.focus.current = Some(Id::new("fresh control"));
            bp.library_query = "fresh filter".into();
            bp.scroller("page").pos = 6.0;
            bp.shortcut_picker = Some(picker());
            assert!(close_picker(&mut bp));
            assert_eq!(bp.focus.current, Some(Id::new("fresh control")));
            assert_eq!(bp.scroller("page").pos, 6.0);
            assert_eq!(bp.library_query, "fresh filter");
        }
    }

    #[test]
    fn program_form_focus_and_controller_back_do_not_dismiss_the_whole_form() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.active = true; bp.tab = Tab::Library; bp.stack.clear();
        let mut picker = Picker::new(7, Vec::new(), String::new());
        let mut draft = CreateProgram { ctx: ctx.clone(), ..Default::default() };
        assert_eq!(draft.focus_id(), create_choose_id());
        let root = std::env::temp_dir();
        let path = root.join("Example.exe");
        draft.chosen = Some((ProgramSource::File { root, path: path.clone() },
            DesktopProgram { name: "Example".into(), exe: path, args: vec![] }));
        assert_eq!(draft.focus_id(), create_add_id());
        draft.browser = Some(ProgramBrowser::new_sync_files(vec![]));
        picker.create_program = Some(draft); bp.shortcut_picker = Some(picker);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.flash = Some((crate::bigpicture::input::Press::B, ui.input(|i| i.time)));
            assert!(close_picker(&mut bp));
            assert_eq!(bp.focus.current, Some(create_add_id()));
            assert!(bp.shortcut_picker.as_ref().unwrap().create_program.as_ref().unwrap().browser.is_none());
        });
        textures.finish(&mut out);
        assert!(close_picker(&mut bp));
        assert!(bp.shortcut_picker.is_none());
    }

    #[test]
    fn custom_cover_browser_rejects_denied_paths_symlinks_and_stores_in_aurora_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home_root = std::fs::canonicalize(tmp.path()).unwrap().join("home");
        let outside_dir = std::fs::canonicalize(tmp.path()).unwrap().join("outside");
        let aurora_store = std::fs::canonicalize(tmp.path()).unwrap().join("aurora-data/custom-covers");
        std::fs::create_dir_all(home_root.join("Pictures")).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        // Hard-denied paths (including /run/vela-npu/power/ and system virtual filesystems).
        for denied in [
            "/run/vela-npu/power",
            "/run/vela-npu/power/mode",
            "/proc/self/environ",
            "/sys/class/backlight",
            "/dev/null",
            "/etc/passwd",
            "/home/user/../etc/shadow",
            "/home/user/shortcuts.vdf",
        ] {
            assert!(is_denied_cover_path(Path::new(denied)), "expected denied: {denied}");
        }
        assert!(is_steam_grid_or_vdf_path(Path::new("/home/u/.steam/steam/userdata/123/config/grid")));
        assert!(is_steam_grid_or_vdf_path(Path::new("/home/u/.steam/steam/userdata/123/config/shortcuts.vdf")));

        // Valid PNG and WebP files inside allowed root; invalid extension & bad magic bytes.
        let valid_png = home_root.join("Pictures/hero.PNG");
        let valid_webp = home_root.join("Pictures/banner.webp");
        let bad_magic = home_root.join("Pictures/fake.png");
        let bad_ext = home_root.join("Pictures/notes.txt");
        let outside_png = outside_dir.join("secret.png");
        std::fs::write(&valid_png, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        std::fs::write(&valid_webp, b"RIFF\x10\x00\x00\x00WEBPVP8 ").unwrap();
        std::fs::write(&bad_magic, b"not a real png").unwrap();
        std::fs::write(&bad_ext, b"plain text").unwrap();
        std::fs::write(&outside_png, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();

        let roots = vec![home_root.clone()];
        let listed = list_cover_dir(&home_root.join("Pictures"), &roots).unwrap();
        let names: Vec<&str> = listed.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"hero.PNG"));
        assert!(names.contains(&"banner.webp"));
        assert!(!names.contains(&"notes.txt"));

        // Outside-root and bad-magic files are rejected.
        assert!(read_and_validate_cover_image(&outside_png, &roots).is_err());
        assert!(read_and_validate_cover_image(&bad_magic, &roots).is_err());
        assert!(read_and_validate_cover_image(&bad_ext, &roots).is_err());

        // Refuses to write into Steam's userdata/*/config/grid/ store.
        let steam_grid = tmp.path().join("userdata/123/config/grid");
        assert!(import_cover_to_aurora_store(&valid_png, &roots, &steam_grid).is_err());

        // Valid cover copies cleanly into Aurora's XDG data dir.
        let stored = import_cover_to_aurora_store(&valid_png, &roots, &aurora_store).unwrap();
        assert!(stored.starts_with(&aurora_store));
        assert_eq!(stored.extension().and_then(|e| e.to_str()), Some("png"));
        assert!(stored.is_file());

        let stored_webp = import_cover_to_aurora_store(&valid_webp, &roots, &aurora_store).unwrap();
        assert_eq!(stored_webp.extension().and_then(|e| e.to_str()), Some("webp"));

        #[cfg(unix)]
        {
            // Symlink escape pointing outside the allowed root is skipped in directory listing and rejected on open.
            let escape_link = home_root.join("Pictures/escape.png");
            std::os::unix::fs::symlink(&outside_png, &escape_link).unwrap();
            let listed_with_sym = list_cover_dir(&home_root.join("Pictures"), &roots).unwrap();
            assert!(!listed_with_sym.iter().any(|e| e.name == "escape.png"));
            assert!(read_and_validate_cover_image(&escape_link, &roots).is_err());

            // Symlinked directory pointing to /run/vela-npu/power or outside is rejected.
            let dir_escape = home_root.join("escape_dir");
            std::os::unix::fs::symlink(&outside_dir, &dir_escape).unwrap();
            assert!(validate_cover_browser_dir(&dir_escape, &roots).is_err());
        }
    }

    #[test]
    fn shortcut_game_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_shortcut_row_colors(true),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_BG,
                SpPalette::GREYNEUTRAL_2,
                SpPalette::BLUE_8,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
            )
        );
        assert_eq!(
            steam_shortcut_row_colors(false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::GREYNEUTRAL_3,
                SpPalette::BLUE_8,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::GREYNEUTRAL_11,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(480.0, 200.0));
            let id = Id::unique("shortcut-game-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(440.0, 76.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, crate::bigpicture::focus::Place::Page);
                apply_shortcut_game_focus_ring(&mut bp, steam_skin, hit.focused && focused_target, bounds, 10.0);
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
}

#[cfg(test)]
mod m29l_library_facets_tests {
    use super::*;

    #[test]
    fn w53_merged_shortcut_label_reservation_is_stable_and_literal_safe() {
        let facts=[("Hades",false,10),("Hades",true,22),("hades",true,21),
            ("#1 · Hades",false,30),("#2 · HADES",true,31),("Celeste",false,40)];
        let labels=merged_shortcut_title_labels(&facts);
        assert_eq!(labels[0],"#3 · Hades");
        assert_eq!(labels[1],"#4 · Hades");
        assert_eq!(labels[2],"#5 · hades");
        assert_eq!(labels[3],"#1 · Hades");
        assert_eq!(labels[4],"#2 · HADES");
        assert_eq!(labels[5],"Celeste");
        assert_eq!(labels.iter().map(|s|s.to_lowercase()).collect::<std::collections::HashSet<_>>().len(),facts.len());
        let reversed:Vec<_>=facts.iter().copied().rev().collect();
        let reverse_labels=merged_shortcut_title_labels(&reversed);
        assert_eq!(reverse_labels.into_iter().rev().collect::<Vec<_>>(),labels);
    }

    #[test]
    fn m29l_nonsteam_disambiguate_matches_real_title_not_duplicate_ordinal() {
        let a = Id::unique(("m29l-dup-hades", 1_u32));
        let b = Id::unique(("m29l-dup-hades", 2_u32));
        let c = Id::unique("m29l-racer");
        let d = Id::unique("m29l-celeste");
        let make = || {
            vec![
                crate::builtin::library::ShortcutRow { key: a, name: "Hades".into(), running: false, custom_cover: None },
                crate::builtin::library::ShortcutRow { key: b, name: "Hades".into(), running: false, custom_cover: None },
                crate::builtin::library::ShortcutRow { key: c, name: "#1 Racer".into(), running: false, custom_cover: None },
                crate::builtin::library::ShortcutRow { key: d, name: "Celeste".into(), running: false, custom_cover: None },
            ]
        };

        // Empty query keeps disambiguated labels while preserving real sort names.
        let all = disambiguate_and_filter_rows_with_names(make(), "");
        assert_eq!(all.len(), 4);
        let hades_rows: Vec<_> = all.iter().filter(|(_, real)| real == "Hades").collect();
        assert_eq!(hades_rows.len(), 2);
        assert!(hades_rows.iter().any(|(row, _)| row.name == "#1 · Hades"));
        assert!(hades_rows.iter().any(|(row, _)| row.name == "#2 · Hades"));

        // Synthetic duplicate ordinals ("#1", "#2", "1", "2", "·") must NEVER match "Hades".
        for q in ["#1", "1"] {
            let hits = disambiguate_and_filter_rows_with_names(make(), q);
            assert_eq!(hits.len(), 1, "query {q:?} must match only real '#1 Racer'");
            assert_eq!(hits[0].0.key, c);
            assert_eq!(hits[0].1, "#1 Racer");
        }
        for q in ["#2", "2", "·"] {
            assert!(
                disambiguate_and_filter_rows_with_names(make(), q).is_empty(),
                "query {q:?} must not match synthetic duplicate labels"
            );
        }

        // Real title query matches both Hades copies and keeps disambiguated display + real sort_name.
        let hits = disambiguate_and_filter_rows_with_names(make(), "  HADES  ");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|(_, real)| real == "Hades"));
        assert!(hits.iter().any(|(row, _)| row.name == "#1 · Hades"));
        assert!(hits.iter().any(|(row, _)| row.name == "#2 · Hades"));
    }

    #[test]
    fn w53_shortcut_runtime_catalog_slow_refresh_never_blocks_paint_or_saves_retired_pin() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let default = ShortcutPropertyValues::default();
        let draft = ShortcutPropertyValues { pin: Some("fixture-tool".into()), ..default.clone() };
        let catalog = Arc::new(vec![(None, "Default".into()), (draft.pin.clone(), "Fixture".into())]);
        let removed = Arc::new(vec![(None, "Default".into())]);
        let never_start = |_| panic!("the pending/fresh snapshot must not start a second read");
        let mut state = ShortcutRuntimeRead::default();

        let mut browse = None;
        assert!(state.advance(now, &draft, |receipt| { browse = Some(receipt); true }).is_none());
        for frame in 1..600 {
            assert!(state.advance(at(frame), &draft, never_start).is_none());
            assert!(!state.fresh(at(frame)));
        }
        assert!(shortcut_runtime_pin_allowed(&default, &default, &[]),
            "a text-only edit still needs no runtime catalog");
        assert!(browse.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(600), rows: Some(catalog.clone()),
        }).is_ok());
        let accepted = state.advance(at(601), &draft, never_start).unwrap();
        assert!(Arc::ptr_eq(&accepted, &catalog));
        assert!(!state.can_save_pin(at(601), &draft), "preview cannot authorize a write");

        state.request_verification(at(602), &draft);
        let mut previous_visit = None;
        assert!(state.advance(at(603), &draft, |receipt| { previous_visit = Some(receipt); true }).is_none());
        // Visit retirement uses a new state, not the receipt of the replaced
        // editor. An old result arriving after the new one cannot authorize it.
        let mut reentered = ShortcutRuntimeRead::default();
        let mut current_visit = None;
        assert!(reentered.advance(at(604), &draft, |receipt| { current_visit = Some(receipt); true }).is_none());
        assert!(current_visit.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(620), rows: Some(catalog.clone()),
        }).is_ok());
        assert!(previous_visit.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(625), rows: Some(catalog.clone()),
        }).is_ok());
        assert!(Arc::ptr_eq(&reentered.advance(at(626), &draft, never_start).unwrap(), &catalog));
        assert!(!reentered.can_save_pin(at(626), &draft));

        reentered.request_verification(at(627), &draft);
        let mut verify = None;
        assert!(reentered.advance(at(628), &draft, |receipt| { verify = Some(receipt); true }).is_none());
        assert!(verify.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(640), rows: Some(removed.clone()),
        }).is_ok());
        assert!(Arc::ptr_eq(&reentered.advance(at(641), &draft, never_start).unwrap(), &removed));
        assert!(!reentered.can_save_pin(at(641), &draft), "a removed tool cannot pass fresh review");
        assert!(!shortcut_runtime_pin_allowed(&default, &draft, &removed));

        reentered.request_verification(at(642), &draft);
        let mut verify = None;
        assert!(reentered.advance(at(643), &draft, |receipt| { verify = Some(receipt); true }).is_none());
        assert!(verify.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(650), rows: Some(catalog.clone()),
        }).is_ok());
        assert!(reentered.advance(at(651), &draft, never_start).is_some());
        assert!(reentered.can_save_pin(at(651), &draft));
        assert!(!reentered.can_save_pin(at(5650), &draft), "expired proof cannot be reused");
        let mut next = None;
        assert!(reentered.advance(at(5650), &draft, |receipt| { next = Some(receipt); true }).is_none());
        assert!(next.unwrap().set(ShortcutRuntimeCompletion {
            finished: at(5700), rows: Some(catalog),
        }).is_ok());
        assert!(reentered.advance(at(5701), &draft, never_start).is_some());
        assert!(!reentered.can_save_pin(at(5701), &draft), "a passive refresh cannot renew old approval");
    }

    #[test]
    fn m46i_shortcut_runtime_separates_long_readback_from_exact_action() {
        use crate::builtin::library::non_steam_runtime_catalog_from;
        use crate::bigpicture::steam_skin_switch::{ActiveSkin, publish_active_skin};

        let cases = [
            ("Proton-W53", "Synthetic bilingual compatibility tool ".repeat(12), "Compatibility", false),
            ("Proton-W53", "合成工具名称保留完整说明".repeat(26), "兼容性", false),
            ("MISSING", "Z".repeat(128), "Compatibility", true),
        ];
        for (key, text, compact, missing) in cases {
            let pin = Some(if missing { text.clone() } else { key.to_owned() });
            let catalog = if missing {
                non_steam_runtime_catalog_from(false, std::iter::empty())
            } else {
                non_steam_runtime_catalog_from(true, [(key.to_owned(), text.clone())])
            };
            assert!(shortcut_runtime_can_cycle(&catalog, &pin));
            if missing {
                assert_eq!(next_shortcut_runtime_pin(&catalog, &pin), Some(None));
            }
            let readback = shortcut_runtime_pin_label(&catalog, &pin);
            assert!(readback.contains(&text));
            let label = format!("{compact}: {readback}");

            for width in [320.0, 480.0] {
                for text_factor in [1.0, 1.5] {
                    for skin in [ActiveSkin::LegacyCompatibility, ActiveSkin::SteamGameMode] {
                        for touch_activation in [false, true] {
                            let ctx = egui::Context::default();
                            ui::install_fonts_with(&ctx, false);
                            publish_active_skin(&ctx, skin);
                            let mut textures = crate::test_textures::FrameTextures::default();
                            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 400.0));
                            let row_width = width - 48.0;
                            let at = pos2(24.0, 108.0);
                            let mut bp = BigPicture::default();
                            let visit = ShortcutVisit {
                                owner: 92_000_089, key: Id::unique("m46i-shortcut"),
                                nonce: 11, login: 5, launch_epoch: 6,
                            };
                            let id = visit.property_control(4);
                            bp.focus.current = Some(id);
                            let mut draft = pin.clone();
                            let mut draft_changes = 0;
                            let target = at + vec2(40.0, 36.0);
                            for (frame, (touch, press, settled, clip_half, owner, expected)) in [
                                (None, false, true, false, 0, false),
                                (Some(true), false, true, false, 0, false),
                                (Some(false), false, true, false, 1, false), // stale release after owner change
                                (None, false, true, false, 0, false),
                                (None, true, false, false, 0, false), // manual scroll retires the prior ticket
                                (None, true, true, true, 0, false), // cropped target never issues a ticket
                                (None, true, true, false, 0, false), // first full reveal is not a new ticket + A
                                (None, false, true, false, 0, false),
                                (touch_activation.then_some(true), !touch_activation, true, false, 0, !touch_activation),
                                (touch_activation.then_some(false), false, true, false, 0, touch_activation),
                                (None, false, true, false, 0, false),
                            ].into_iter().enumerate() {
                                let mut events = Vec::new();
                                if let Some(down) = touch {
                                    events.push(egui::Event::PointerMoved(target));
                                    events.push(egui::Event::PointerButton {
                                        pos: target, button: egui::PointerButton::Primary, pressed: down,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                    events.push(egui::Event::Touch {
                                        pos: target, device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                                        phase: if down { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                                        force: None,
                                    });
                                }
                                let mut out = ctx.run_ui(egui::RawInput {
                                    screen_rect: Some(screen), time: Some(1.0 + frame as f64 * 0.04),
                                    events, ..Default::default()
                                }, |ui| {
                                    let (face, separated) = shortcut_runtime_compat_face(
                                        ui, &label, compact, icons::GEAR, row_width, 1.0, text_factor);
                                    let (icon, face_label) = face.expect("complete bounded face");
                                    let width = paint::pill_width(ui, icon.is_some(), face_label, 1.0);
                                    let rect = shortcut_button_hit_rect(at, width, 1.0, paint::is_steam_skin_ctx(ui.ctx()));
                                    assert!(separated && face_label != label);
                                    assert!(rect.right() <= screen.right() - 24.0);
                                    let status = shortcut_runtime_status_galley(
                                        ui.painter(), &label, egui::Color32::WHITE, row_width, text_factor);
                                    assert_eq!(status.text(), label);
                                    assert!(!status.elided);
                                    assert!(status.rows.len() > 1 && status.size().x <= row_width + 1.0);
                                    let mut clip = screen;
                                    if clip_half { clip.max.x = rect.center().x; }
                                    ui.set_clip_rect(clip);
                                    ui.painter().galley(at + vec2(0.0, 76.0), status, egui::Color32::WHITE);
                                    bp.recording_fresh_a = press;
                                    bp.focus.begin(ui, None, press);
                                    let controller = bp.focus.controller_press_on(id);
                                    let hit = bp.focus.item(ui, id, rect, clip, super::super::focus::Place::Page);
                                    let response = hit.response.as_ref().unwrap();
                                    assert_eq!(response.rect, rect.intersect(clip));
                                    assert_eq!(response.interact_rect, rect.intersect(clip));
                                    let stamp = ShortcutActionStamp {
                                        visit: ShortcutVisit { owner: visit.owner + owner, ..visit.clone() },
                                        page_epoch: 2, stage: "properties", action: "property-compat",
                                        control: id, online: true, target: (draft.clone(), catalog.clone()),
                                        name: String::new(), cover: None, rect, clip,
                                    };
                                    let act = visible_shortcut_action(&mut bp, ui, stamp, &hit, controller,
                                        settled, shortcut_runtime_can_cycle(&catalog, &draft));
                                    assert_eq!(act, expected, "{width}pt / {text_factor} / {skin:?}");
                                    if act {
                                        draft = next_shortcut_runtime_pin(&catalog, &draft).unwrap();
                                        draft_changes += 1;
                                    }
                                });
                                textures.finish(&mut out);
                            }
                            assert_eq!(draft_changes, 1);
                            assert_eq!(draft, next_shortcut_runtime_pin(&catalog, &pin).unwrap());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn m29l_shortcut_runtime_catalog_refresh_removal_reorder_broken_pin_and_decky() {
        use crate::builtin::library::{non_steam_runtime_catalog_from, Library};

        let owner = model::account_to_steam_id(92_000_088);
        let mut lib = Library::default();
        let mut state = client::State::default();
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let login = client::Event::LoggedIn { steam_id: owner, account: "m29l_sc".into() };
        state.apply(&login);
        state.apply(&client::Event::LaunchEpoch { owner, epoch: 6 });
        {
            use extensions::Extension;
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&login, &mut ctx);
        }

        let catalog_initial = non_steam_runtime_catalog_from(
            true,
            [
                ("Proton-Old-7.0".to_owned(), "Proton Old 7.0".to_owned()),
                ("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned()),
                ("GE-Proton9-2".to_owned(), "GE-Proton 9-2".to_owned()),
            ],
        );
        // Seed a real custom shortcut whose stored pin later disappears from discovery.
        assert_eq!(
            lib.import_shortcuts(vec![local::shortcuts::Shortcut {
                app_id: 0x9000_0088,
                name: "Local Game".into(),
                exe: "/synthetic/local-game".into(),
                start_dir: "/synthetic".into(),
                launch_options: "--safe".into(),
                ..Default::default()
            }]),
            1
        );
        let custom_key = {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.shortcut_rows(&mut ctx)[0].key
        };
        let d0 = lib.shortcut_property_draft(owner, custom_key).unwrap();
        let mut seeded = d0.values.clone();
        seeded.pin = Some("Proton-Old-7.0".into());
        let custom_key = lib.commit_shortcut_properties_in_catalog(&d0, seeded, Some(&catalog_initial)).unwrap();
        let stored_broken = std::sync::Arc::new(lib.shortcut_property_draft(owner, custom_key).unwrap());
        assert_eq!(stored_broken.values.pin.as_deref(), Some("Proton-Old-7.0"));

        // Active catalog on editor open no longer contains Proton-Old-7.0.
        let catalog_a = non_steam_runtime_catalog_from(
            true,
            [
                ("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned()),
                ("GE-Proton9-2".to_owned(), "GE-Proton 9-2".to_owned()),
            ],
        );
        let visit = ShortcutVisit { owner, key: custom_key, nonce: 11, login: 5, launch_epoch: 6 };
        let mut editor = ShortcutPropertiesEditor {
            visit: visit.clone(),
            page_epoch: 2,
            values: stored_broken.values.clone(),
            expected: stored_broken.clone(),
            keyboard: None,
            keyboard_started: 0,
            limit_rejected: false,
            field_error: None,
            compatible: Arc::new(catalog_a.clone()),
            runtime: Default::default(),
        };

        // 1. Existing unavailable stored pin is retained and labeled without selecting another runtime.
        assert_eq!(
            shortcut_runtime_pin_label(&editor.compatible, &editor.values.pin),
            format!("Proton-Old-7.0 ({})", t!("Unavailable"))
        );
        assert_eq!(
            shortcut_runtime_pin_label(&editor.compatible, &Some("../secret/path".into())),
            t!("Unavailable")
        );
        // Even on a single-entry [Default] catalog (e.g. Windows), cycling can reset an unavailable pin to Default.
        let default_only = non_steam_runtime_catalog_from(false, std::iter::empty());
        assert!(shortcut_runtime_can_cycle(&default_only, &editor.values.pin));
        assert_eq!(next_shortcut_runtime_pin(&default_only, &editor.values.pin), Some(None));
        assert!(!shortcut_runtime_can_cycle(&default_only, &None));

        // Unrelated text edit with unchanged broken pin is allowed to Save.
        editor.values.name = "Local Game Edited".into();
        assert!(shortcut_runtime_pin_allowed(&editor.expected.values, &editor.values, &editor.compatible));

        // 2. Reorder discovery while editor stays open: drafted live pin survives by identity,
        //    next cycle follows the new order, and previously settled action inputs are retired.
        editor.values.pin = Some("GE-Proton9-2".into());
        assert!(shortcut_runtime_pin_allowed(&editor.expected.values, &editor.values, &editor.compatible));
        let catalog_reordered = non_steam_runtime_catalog_from(
            true,
            [
                ("GE-Proton9-2".to_owned(), "GE-Proton 9-2".to_owned()),
                ("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned()),
            ],
        );

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(640.0, 480.0));
        // Both a real normal short face and a narrow expanded face use the
        // same measured row that the held/reordered controller test stamps.
        ui::install_fonts_with(&ctx, false);
        let mut compat_rect = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let short = "Compatibility: GE";
            let (face, separate) = shortcut_runtime_compat_face(
                ui, short, "Compatibility", icons::GEAR, 432.0, 1.0, 1.0);
            assert_eq!(face, Some((Some(icons::GEAR), short)));
            assert!(!separate);
            let label = format!("Compatibility: {}", "Long migrated title ".repeat(32));
            let (face, separate) = shortcut_runtime_compat_face(
                ui, &label, "Compatibility", icons::GEAR, 272.0, 1.0, 1.5);
            assert!(separate);
            let (icon, caption) = face.unwrap();
            let width = paint::pill_width(ui, icon.is_some(), caption, 1.0);
            compat_rect = shortcut_button_hit_rect(pos2(24.0, 120.0), width, 1.0, true);
            assert!(compat_rect.right() <= 296.0);
        });
        textures.finish(&mut out);
        let save_rect = shortcut_button_hit_rect(pos2(24.0, 210.0), 140.0, 1.0, true);
        let compat_id = visit.property_control(4);
        let save_id = visit.property_control(5);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(compat_id);
        let stamp_compat = |ed: &ShortcutPropertiesEditor| ShortcutActionStamp {
            visit: visit.clone(),
            page_epoch: ed.page_epoch,
            stage: "properties",
            action: "property-compat",
            control: compat_id,
            online: true,
            target: (ed.expected.clone(), ed.values.pin.clone(), ed.compatible.clone()),
            name: String::new(),
            cover: None,
            rect: compat_rect,
            clip: screen,
        };
        let stamp_save = |ed: &ShortcutPropertiesEditor| ShortcutActionStamp {
            visit: visit.clone(),
            page_epoch: ed.page_epoch,
            stage: "properties",
            action: "save",
            control: save_id,
            online: true,
            target: (ed.expected.clone(), ed.values.clone(), Some(ed.compatible.clone()), false),
            name: "Local Game".into(),
            cover: None,
            rect: save_rect,
            clip: screen,
        };

        // Frame 1: settle both controls against catalog_a.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let hit_c = bp.focus.item(ui, compat_id, compat_rect, screen, crate::bigpicture::focus::Place::Page);
            let hit_s = bp.focus.item(ui, save_id, save_rect, screen, crate::bigpicture::focus::Place::Page);
            assert!(!visible_shortcut_action(&mut bp, ui, stamp_compat(&editor), &hit_c, false, true, true));
            assert!(!visible_shortcut_action(&mut bp, ui, stamp_save(&editor), &hit_s, false, true, true));
        });
        textures.finish(&mut out);

        // Discovery reorders before Frame 2: refresh keeps GE-Proton9-2, updates cycle order,
        // and retires old settled inputs so A on Frame 2 cannot act on stale options.
        assert!(refresh_shortcut_runtime_catalog(&mut editor, catalog_reordered.clone()));
        assert_eq!(editor.values.pin.as_deref(), Some("GE-Proton9-2"));
        assert_eq!(
            next_shortcut_runtime_pin(&editor.compatible, &editor.values.pin),
            Some(Some("GE-Proton9-1".to_owned()))
        );
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            retire_shortcut_runtime_inputs(ui, true);
            bp.recording_fresh_a = true;
            bp.focus.begin(ui, None, true);
            let before = bp.focus.controller_press_on(compat_id);
            let hit_c = bp.focus.item(ui, compat_id, compat_rect, screen, crate::bigpicture::focus::Place::Page);
            assert!(
                !visible_shortcut_action(&mut bp, ui, stamp_compat(&editor), &hit_c, before, true, true),
                "reordered catalog must retire stale compatibility input"
            );
        });
        textures.finish(&mut out);

        // Once the refreshed catalog settles on Frame 2, a fresh A on Frame 3 is accepted.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.recording_fresh_a = true;
            bp.focus.begin(ui, None, true);
            let before = bp.focus.controller_press_on(compat_id);
            let hit_c = bp.focus.item(ui, compat_id, compat_rect, screen, crate::bigpicture::focus::Place::Page);
            assert!(
                visible_shortcut_action(&mut bp, ui, stamp_compat(&editor), &hit_c, before, true, true),
                "fresh A after refreshed catalog settles must be accepted"
            );
        });
        textures.finish(&mut out);

        // 3. Removal of drafted pin while editor stays open retires draft back to stored broken pin
        //    without auto-selecting another runtime.
        let catalog_removed = non_steam_runtime_catalog_from(
            true,
            [("GE-Proton9-1".to_owned(), "GE-Proton 9-1".to_owned())],
        );
        assert!(refresh_shortcut_runtime_catalog(&mut editor, catalog_removed.clone()));
        assert_eq!(editor.values.pin.as_deref(), Some("Proton-Old-7.0"));
        assert!(!refresh_shortcut_runtime_catalog(&mut editor, catalog_removed.clone()));

        // 4. Active Decky-managed (plugin: true) shortcut preserves read-only fields across refreshes.
        lib.apply_plugin_shortcuts_snapshot(
            owner,
            vec![(
                local::shortcuts::Shortcut {
                    app_id: 0x8200_0088,
                    name: "Decky Game".into(),
                    exe: "/synthetic/decky-bin".into(),
                    start_dir: "/synthetic/decky".into(),
                    launch_options: "--decky-flag".into(),
                    ..Default::default()
                },
                local::shortcuts::ShortcutOrigin::Plugin {
                    source_plugin: "synthetic-decky".into(),
                    desktop_entry: String::new(),
                },
            )],
        );
        let plugin_key = {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.shortcut_rows(&mut ctx)
                .into_iter()
                .find(|row| row.name == "Decky Game")
                .unwrap()
                .key
        };
        let pd0 = lib.shortcut_property_draft(owner, plugin_key).unwrap();
        assert!(pd0.plugin);
        let mut seed_decky = pd0.values.clone();
        seed_decky.pin = Some("Proton-Old-7.0".into());
        assert_eq!(
            lib.commit_shortcut_properties_in_catalog(&pd0, seed_decky, Some(&catalog_initial)).unwrap(),
            plugin_key
        );
        let decky_draft = std::sync::Arc::new(lib.shortcut_property_draft(owner, plugin_key).unwrap());
        let mut decky_editor = ShortcutPropertiesEditor {
            visit: ShortcutVisit { owner, key: plugin_key, nonce: 12, login: 5, launch_epoch: 6 },
            page_epoch: 3,
            values: decky_draft.values.clone(),
            expected: decky_draft.clone(),
            keyboard: None,
            keyboard_started: 0,
            limit_rejected: false,
            field_error: None,
            compatible: Arc::new(catalog_a),
            runtime: Default::default(),
        };
        decky_editor.values.pin = Some("GE-Proton9-2".into());
        assert!(refresh_shortcut_runtime_catalog(&mut decky_editor, catalog_removed));
        assert_eq!(decky_editor.values.pin.as_deref(), Some("Proton-Old-7.0"));
        assert_eq!(decky_editor.values.name, decky_editor.expected.values.name);
        assert_eq!(decky_editor.values.exe, decky_editor.expected.values.exe);
        assert_eq!(decky_editor.values.start_dir, decky_editor.expected.values.start_dir);
        assert_eq!(decky_editor.values.args, decky_editor.expected.values.args);
        assert!(shortcut_runtime_pin_allowed(&decky_editor.expected.values, &decky_editor.values, &decky_editor.compatible));
        decky_editor.values.pin = Some("GE-Proton9-2".into());
        assert!(!shortcut_runtime_pin_allowed(&decky_editor.expected.values, &decky_editor.values, &decky_editor.compatible));
    }
}

#[cfg(test)]
mod m31m_lepton_options_tests {
    use super::*;
    use crate::bigpicture::steam_ui::library::{CollectionKey, LibraryFilterDrawerState, LibraryTab, ShortcutStop};
    use crate::builtin::library::{Library, ShortcutRow};
    use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton};
    use extensions::Extension as _;

    fn sample_resolved_shortcut(owner: u64, name: &str) -> (Id, ResolvedShortcutLaunch) {
        let mut lib = Library::default();
        let mut state = client::State::default();
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let login = client::Event::LoggedIn { steam_id: owner, account: "m31m_fixture".into() };
        state.apply(&login);
        let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.on_event(&login, &mut ctx);
        assert_eq!(
            lib.import_shortcuts(vec![Shortcut {
                app_id: 0x9000_0031,
                name: name.into(),
                exe: "/synthetic/lepton/fixture.apk".into(),
                start_dir: "/synthetic/lepton".into(),
                launch_options: "%command%".into(),
                ..Default::default()
            }]),
            1
        );
        let key = lib.shortcut_rows(&ctx)[0].key;
        let target = lib.resolve_shortcut_launch_by_key(key).expect("resolved synthetic shortcut");
        (key, target)
    }

    fn collect_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                egui::Shape::Vec(children) => {
                    for child in children {
                        walk(child, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    #[test]
    fn m31m_stop_lepton_route_guard_allows_nonsteam_local_group_and_detail_only() {
        let owner = model::account_to_steam_id(31_001);
        let other_owner = model::account_to_steam_id(31_002);
        let (key, target) = sample_resolved_shortcut(owner, "Synthetic Lepton");
        let other_key = Id::unique("m31m-other-shortcut");
        let login = 7;
        let launch_epoch = 11;
        let visit = ShortcutVisit { owner, key, nonce: 15, login, launch_epoch };

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focused_results = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let check = |bp: &BigPicture, viewer, login_ep, launch_ep, demo, exiting, k, o, launch_id| {
                lepton_stop_allowed(bp, ui, viewer, login_ep, launch_ep, demo, exiting, k, o, launch_id)
            };

            // 1. NonSteam Library page.
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.tab = Tab::Library;
            bp.steam_library_tab = LibraryTab::NonSteam;
            focused_results.push(("nonsteam_ok", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            focused_results.push(("launch_zero", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 0)));
            focused_results.push(("owner_zero", check(&bp, Some(0), login, launch_epoch, false, false, key, 0, 42)));
            focused_results.push(("wrong_viewer", check(&bp, Some(other_owner), login, launch_epoch, false, false, key, owner, 42)));
            focused_results.push(("demo_blocked", check(&bp, Some(owner), login, launch_epoch, true, false, key, owner, 42)));
            focused_results.push(("exiting_blocked", check(&bp, Some(owner), login, launch_epoch, false, true, key, owner, 42)));

            bp.steam_library_collection = Some((CollectionKey::LocalGroup { owner, id: 1 }, "Stale".into()));
            focused_results.push(("nonsteam_with_drill", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.steam_library_collection = None;

            bp.tab = Tab::Home;
            focused_results.push(("home_with_stale_nonsteam_tab", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.tab = Tab::Library;

            // 2. Collections tab drilled into a verified same-owner LocalGroup (Options -> Stop).
            bp.steam_library_tab = LibraryTab::Collections;
            focused_results.push(("collections_root_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            bp.steam_library_collection = Some((CollectionKey::LocalGroup { owner, id: 42 }, "Handheld".into()));
            focused_results.push(("local_group_drill_ok", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            bp.library_filter_drawer = Some(LibraryFilterDrawerState::options_menu(1.0));
            focused_results.push(("options_drawer_still_open", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.library_filter_drawer = None;

            bp.steam_library_collection = Some((CollectionKey::LocalGroup { owner: other_owner, id: 42 }, "Foreign".into()));
            focused_results.push(("foreign_local_group_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            for disallowed in [
                CollectionKey::AccountStatic { owner, id: "fav".into() },
                CollectionKey::LocalStaticSnapshot { owner, id: "snap".into() },
                CollectionKey::AccountDynamic { owner, id: "dyn".into() },
                CollectionKey::DeviceDynamic { owner, id: "dev".into() },
            ] {
                bp.steam_library_collection = Some((disallowed, "Other".into()));
                focused_results.push(("non_local_group_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            }

            bp.steam_library_collection = Some((CollectionKey::LocalGroup { owner, id: 42 }, "Handheld".into()));
            bp.steam_library_tab = LibraryTab::AllGames;
            focused_results.push(("all_games_with_drill_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            // 3. Shortcut Detail route (including entry from Main Menu while Home tab is underneath).
            bp.tab = Tab::Home;
            bp.steam_library_tab = LibraryTab::AllGames;
            bp.steam_library_collection = None;
            bp.stack = vec![visit.route("detail")];
            focused_results.push(("detail_without_bound_visit", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    shortcut_visit_id(),
                    BoundShortcutVisit { visit: visit.clone(), target: Some(target.clone()) },
                );
            });
            focused_results.push(("detail_bound_ok", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            focused_results.push(("detail_wrong_key", check(&bp, Some(owner), login, launch_epoch, false, false, other_key, owner, 42)));
            focused_results.push(("detail_wrong_login", check(&bp, Some(owner), login + 1, launch_epoch, false, false, key, owner, 42)));
            focused_results.push(("detail_wrong_launch_epoch", check(&bp, Some(owner), login, launch_epoch + 1, false, false, key, owner, 42)));

            bp.stack = vec![visit.route("detail"), visit.route("manage")];
            focused_results.push(("manage_stage_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.stack = vec![visit.route("detail"), visit.route("manage"), visit.route("properties")];
            focused_results.push(("properties_stage_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));

            // Modal / in-game / inactive / retired-visit invariants.
            bp.stack = vec![visit.route("detail")];
            bp.surface = super::super::PictureSurface::Drawer;
            focused_results.push(("in_game_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.surface = super::super::PictureSurface::Launcher;

            bp.active = false;
            focused_results.push(("inactive_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.active = true;

            bp.launch_dialog = true;
            focused_results.push(("launch_dialog_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.launch_dialog = false;

            bp.shortcut_picker = Some(Picker::new(owner, Vec::new(), String::new()));
            focused_results.push(("picker_open_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
            bp.shortcut_picker = None;

            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    shortcut_visit_id(),
                    BoundShortcutVisit::<ResolvedShortcutLaunch> { visit: visit.clone(), target: None },
                );
            });
            focused_results.push(("retired_visit_blocked", check(&bp, Some(owner), login, launch_epoch, false, false, key, owner, 42)));
        });
        textures.finish(&mut out);

        for (case, allowed) in focused_results {
            let expected = matches!(case, "nonsteam_ok" | "local_group_drill_ok" | "detail_bound_ok");
            assert_eq!(allowed, expected, "unexpected route guard verdict for {case}");
        }

        // Unfocused window must reject even a valid LocalGroup drill.
        let mut unfocused_allowed = true;
        let mut out = ctx.run_ui(egui::RawInput { focused: false, ..Default::default() }, |ui| {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.tab = Tab::Library;
            bp.steam_library_tab = LibraryTab::Collections;
            bp.steam_library_collection = Some((CollectionKey::LocalGroup { owner, id: 42 }, "Handheld".into()));
            unfocused_allowed = lepton_stop_allowed(
                &bp, ui, Some(owner), login, launch_epoch, false, false, key, owner, 42,
            );
        });
        textures.finish(&mut out);
        assert!(!unfocused_allowed);
    }

    #[test]
    fn m31m_shortcut_detail_lepton_stop_states_reentry_and_timeout_repaint() {
        let owner = model::account_to_steam_id(31_010);
        let other_owner = model::account_to_steam_id(31_011);
        let (key, target) = sample_resolved_shortcut(owner, "Synthetic Lepton 冒险");
        let login = 3;
        let launch_epoch = 8;
        let mut visit = ShortcutVisit { owner, key, nonce: 21, login, launch_epoch };

        // Pure snapshot projection checks.
        let ready_42 = DetailLeptonStop::from_snapshot(false, true, owner, None, Some(42));
        assert_eq!(ready_42.stop, Some(ShortcutStop::Ready { owner, launch_id: 42 }));
        assert_eq!(ready_42.ready_target(owner), Some(42));
        assert_eq!(ready_42.ready_target(other_owner), None);
        assert_eq!(ready_42.status_label(), t!("Running"));
        assert_eq!(ready_42.repaint_after, None);

        let pending_6s = DetailLeptonStop::from_snapshot(false, true, owner, Some((42, Duration::from_secs(6))), Some(42));
        assert_eq!(pending_6s.stop, Some(ShortcutStop::Pending { launch_id: 42 }));
        assert_eq!(pending_6s.ready_target(owner), None);
        assert_eq!(pending_6s.status_label(), t!("Stopping…"));
        assert_eq!(pending_6s.repaint_after, Some(Duration::from_secs(6)));

        let unconfirmed_42 = DetailLeptonStop::from_snapshot(false, true, owner, Some((42, Duration::ZERO)), None);
        assert_eq!(unconfirmed_42.stop, Some(ShortcutStop::Unconfirmed { launch_id: 42 }));
        assert_eq!(unconfirmed_42.ready_target(owner), None);
        assert_eq!(unconfirmed_42.status_label(), t!("Not confirmed"));
        assert_eq!(unconfirmed_42.repaint_after, None);

        for inert in [
            DetailLeptonStop::from_snapshot(true, true, owner, Some((42, Duration::from_secs(5))), Some(42)),
            DetailLeptonStop::from_snapshot(false, false, owner, Some((42, Duration::from_secs(5))), Some(42)),
            DetailLeptonStop::from_snapshot(false, true, 0, None, Some(42)),
            DetailLeptonStop::from_snapshot(false, true, owner, Some((0, Duration::from_secs(5))), None),
            DetailLeptonStop::from_snapshot(false, true, owner, None, Some(0)),
            DetailLeptonStop::from_snapshot(false, true, owner, None, None),
        ] {
            assert_eq!(inert, DetailLeptonStop::NONE);
            assert_eq!(inert.status_label(), t!("Running"));
            assert_eq!(inert.ready_target(owner), None);
            assert_eq!(inert.repaint_after, None);
        }

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });

        let row = ShortcutRow {
            key,
            name: "Synthetic Lepton 冒险".into(),
            running: true,
            custom_cover: None,
        };
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.tab = Tab::Home;
        bp.stack = vec![visit.route("detail")];
        bp.page_focus_epoch = 4;
        let theme = ui::Theme::default();
        let mut frame_idx = 0u64;

        let mut run_detail = |bp: &mut BigPicture,
                              visit: &ShortcutVisit,
                              stage: &'static str,
                              detail_stop: DetailLeptonStop,
                              screen: Rect,
                              scale: f32,
                              press: bool,
                              fresh_a: bool,
                              events: Vec<Event>| {
            frame_idx += 1;
            let now = 1.0 + frame_idx as f64 / 60.0;
            let view = Rect::from_min_max(pos2(16.0, 48.0), pos2(screen.right() - 16.0, screen.bottom() - 24.0));
            let mut rendered = None;
            let mut focused_rect = None;
            let mut guard_ok = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(
                            shortcut_visit_id(),
                            BoundShortcutVisit { visit: visit.clone(), target: Some(target.clone()) },
                        );
                    });
                    bp.preferred = None;
                    bp.recording_fresh_a = fresh_a;
                    bp.focus.begin(ui, None, press);
                    let res = draw_shortcut_detail_body(
                        bp,
                        ui,
                        ShortcutDetailUi {
                            cover_failure: None,
                            theme: &theme,
                            scale,
                            view,
                            pad: 16.0 * scale,
                            stick_scroll: 0.0,
                            online: true,
                            scope_open: !bp.in_game() && bp.page() == visit.route(stage),
                        },
                        view.top(),
                        view.top() + 12.0 * scale,
                        visit,
                        stage,
                        &row,
                        &target,
                        None,
                        detail_stop,
                    );
                    focused_rect = bp.focus.focused().map(|(rect, _)| rect);
                    if let Some(launch_id) = res.ready_stop_launch {
                        guard_ok = lepton_stop_allowed(
                            bp, ui, Some(owner), login, launch_epoch, false, false, key, owner, launch_id,
                        );
                    }
                    let first: Vec<Id> = bp.preferred.into_iter().collect();
                    let back = visit.detail_control(stage, "back");
                    bp.focus.end(&first, back);
                    rendered = Some(res);
                },
            );
            textures.finish(&mut out);
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            let texts = collect_texts(&out.shapes);
            (rendered.expect("detail body rendered"), texts, delay, focused_rect, guard_ok)
        };

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));

        // Consume egui's bootstrap repaint frames before asserting repaint_delay contracts.
        for _ in 0..3 {
            let _ = run_detail(&mut bp, &visit, "detail", DetailLeptonStop::NONE, screen, 1.0, false, false, vec![]);
        }

        // 1. Ready state: Stop button appears, first-frame press is rejected, relaunch launch_id swap is rejected,
        //    then settled fresh A and primary pointer click are accepted with exact launch_id.
        bp.focus.current = Some(visit.detail_stop_control(42));
        let (r1, texts1, _, _, guard1) = run_detail(&mut bp, &visit, "detail", ready_42, screen, 1.0, true, true, vec![]);
        assert_eq!(r1.action, None, "first shown frame must not activate Stop");
        assert_eq!(r1.ready_stop_launch, Some(42));
        assert!(guard1);
        assert!(texts1.iter().any(|s| s == t!("Stop")));
        assert!(texts1.iter().any(|s| s == t!("Running")));
        assert!(!texts1.iter().any(|s| s == t!("Play")));
        assert!(!texts1.iter().any(|s| s == t!("Stopping…")));
        assert!(!texts1.iter().any(|s| s == t!("Not confirmed")));

        let ready_43 = DetailLeptonStop::from_snapshot(false, true, owner, None, Some(43));
        bp.focus.current = Some(visit.detail_stop_control(43));
        let (r2, _, _, _, _) = run_detail(&mut bp, &visit, "detail", ready_43, screen, 1.0, true, true, vec![]);
        assert_eq!(r2.action, None, "relaunch with a new launch_id must not inherit old Stop stamp");

        // Drain the reveal repaint from r2, then verify a settled quiet Ready frame requests no repaint.
        let _ = run_detail(&mut bp, &visit, "detail", ready_43, screen, 1.0, false, false, vec![]);
        let _ = run_detail(&mut bp, &visit, "detail", ready_43, screen, 1.0, false, false, vec![]);
        let (r3, _, delay3, stop_rect, _) = run_detail(&mut bp, &visit, "detail", ready_43, screen, 1.0, false, false, vec![]);
        assert_eq!(r3.action, None);
        assert_eq!(delay3, Duration::MAX);
        let stop_center = stop_rect.expect("settled Stop control rect").center();

        // Settled fresh A activates Stop for exact launch_id=43.
        let (r4, _, _, _, guard4) = run_detail(&mut bp, &visit, "detail", ready_43, screen, 1.0, true, true, vec![]);
        assert_eq!(r4.action, Some("stop"));
        assert_eq!(r4.ready_stop_launch, Some(43));
        assert!(guard4);

        // Primary pointer down -> up on settled Stop activates Stop.
        let (r_down, _, _, _, _) = run_detail(
            &mut bp, &visit, "detail", ready_43, screen, 1.0, false, false,
            vec![
                Event::PointerMoved(stop_center),
                Event::PointerButton { pos: stop_center, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            ],
        );
        assert_eq!(r_down.action, None);
        let (r_up, _, _, _, _) = run_detail(
            &mut bp, &visit, "detail", ready_43, screen, 1.0, false, false,
            vec![Event::PointerButton { pos: stop_center, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
        );
        assert_eq!(r_up.action, Some("stop"));
        assert_eq!(r_up.ready_stop_launch, Some(43));

        // A launch_id swap between pointer down and release must reject the delayed release.
        let ready_swap = DetailLeptonStop::from_snapshot(false, true, owner, None, Some(430));
        let (r_swap_down, _, _, _, _) = run_detail(
            &mut bp, &visit, "detail", ready_43, screen, 1.0, false, false,
            vec![
                Event::PointerMoved(stop_center),
                Event::PointerButton { pos: stop_center, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            ],
        );
        assert_eq!(r_swap_down.action, None);
        let (r_swap_up, _, _, _, _) = run_detail(
            &mut bp, &visit, "detail", ready_swap, screen, 1.0, false, false,
            vec![Event::PointerButton { pos: stop_center, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
        );
        assert_eq!(r_swap_up.action, None, "delayed pointer release must not stop a replacement launch_id");

        // 2. Pending state: Stop disappears, focus recovers to a live page control, Stopping… shown, single bounded repaint scheduled.
        bp.focus.current = Some(visit.detail_stop_control(43));
        let pending_43 = DetailLeptonStop::from_snapshot(false, true, owner, Some((43, Duration::from_secs(6))), None);
        let (r_pend, texts_pend, delay_pend_first, _, _) = run_detail(&mut bp, &visit, "detail", pending_43, screen, 1.0, false, false, vec![]);
        assert_eq!(r_pend.action, None);
        assert_eq!(r_pend.ready_stop_launch, None);
        assert_eq!(bp.preferred, Some(visit.detail_control("detail", "back")));
        assert_ne!(bp.focus.current, Some(visit.detail_stop_control(43)));
        assert!(bp.focus.current.is_some());
        assert!(texts_pend.iter().any(|s| s == t!("Stopping…")));
        assert!(!texts_pend.iter().any(|s| s == t!("Stop")));
        assert!(!texts_pend.iter().any(|s| s == t!("Running")));
        assert!(!texts_pend.iter().any(|s| s == t!("Not confirmed")));
        assert!(delay_pend_first <= Duration::from_secs(6));
        // Quiet Pending frame (after draining pointer input wake) must schedule the exact single deadline, not spin at 0ms.
        let _ = run_detail(&mut bp, &visit, "detail", pending_43, screen, 1.0, false, false, vec![]);
        let (_, _, delay_pend, _, _) = run_detail(&mut bp, &visit, "detail", pending_43, screen, 1.0, false, false, vec![]);
        assert!(delay_pend > Duration::ZERO && delay_pend <= Duration::from_secs(6), "expected bounded deadline wake, got {delay_pend:?}");

        // 3. Unconfirmed state (deadline elapsed): Not confirmed shown, no Stop button, no repaint scheduled.
        let unconfirmed_43 = DetailLeptonStop::from_snapshot(false, true, owner, Some((43, Duration::ZERO)), None);
        let (r_unconf, texts_unconf, delay_unconf, _, _) = run_detail(&mut bp, &visit, "detail", unconfirmed_43, screen, 1.0, false, false, vec![]);
        assert_eq!(r_unconf.action, None);
        assert!(texts_unconf.iter().any(|s| s == t!("Not confirmed")));
        assert!(!texts_unconf.iter().any(|s| s == t!("Stop")));
        assert!(!texts_unconf.iter().any(|s| s == t!("Running")));
        assert!(!texts_unconf.iter().any(|s| s == t!("Stopping…")));
        assert_eq!(delay_unconf, Duration::MAX);

        // 4. Manage -> Back -> Detail re-entry preserves Stopping… and schedules timeout repaint.
        bp.stack = vec![visit.route("detail"), visit.route("manage")];
        bp.page_focus_epoch += 1;
        let pending_4s = DetailLeptonStop::from_snapshot(false, true, owner, Some((43, Duration::from_secs(4))), None);
        let (_, texts_manage, delay_manage, _, _) = run_detail(&mut bp, &visit, "manage", pending_4s, screen, 1.0, false, false, vec![]);
        assert!(texts_manage.iter().any(|s| s == t!("Stopping…")));
        assert!(!texts_manage.iter().any(|s| s == t!("Stop")));
        assert!(delay_manage > Duration::ZERO && delay_manage <= Duration::from_secs(4));

        bp.stack = vec![visit.route("detail")];
        bp.page_focus_epoch += 1;
        let pending_3s = DetailLeptonStop::from_snapshot(false, true, owner, Some((43, Duration::from_secs(3))), None);
        let (_, texts_return, delay_return, _, _) = run_detail(&mut bp, &visit, "detail", pending_3s, screen, 1.0, false, false, vec![]);
        assert!(texts_return.iter().any(|s| s == t!("Stopping…")));
        assert!(!texts_return.iter().any(|s| s == t!("Running")));
        assert!(delay_return > Duration::ZERO && delay_return <= Duration::from_secs(3));

        // 5. Fresh Detail re-entry (new visit nonce, e.g. Main Menu -> Running Shortcut -> View game details)
        //    across Ready, Pending, and Unconfirmed.
        visit.nonce += 1;
        bp.stack = vec![visit.route("detail")];
        bp.page_focus_epoch += 1;
        let ready_44 = DetailLeptonStop::from_snapshot(false, true, owner, None, Some(44));
        bp.focus.current = Some(visit.detail_stop_control(44));
        let (r_re_ready, texts_re_ready, _, _, _) = run_detail(&mut bp, &visit, "detail", ready_44, screen, 1.0, true, true, vec![]);
        assert_eq!(r_re_ready.action, None, "re-entry must require a fresh settled frame before Stop activates");
        assert!(texts_re_ready.iter().any(|s| s == t!("Stop")));
        assert!(texts_re_ready.iter().any(|s| s == t!("Running")));

        // Drain blocked-press reveal wake before checking bounded Pending repaint.
        let _ = run_detail(&mut bp, &visit, "detail", ready_44, screen, 1.0, false, false, vec![]);
        let _ = run_detail(&mut bp, &visit, "detail", ready_44, screen, 1.0, false, false, vec![]);
        let pending_44 = DetailLeptonStop::from_snapshot(false, true, owner, Some((44, Duration::from_secs(5))), None);
        let (_, texts_re_pend, delay_re_pend, _, _) = run_detail(&mut bp, &visit, "detail", pending_44, screen, 1.0, false, false, vec![]);
        assert!(texts_re_pend.iter().any(|s| s == t!("Stopping…")));
        assert!(!texts_re_pend.iter().any(|s| s == t!("Stop")));
        assert!(delay_re_pend > Duration::ZERO && delay_re_pend <= Duration::from_secs(5));

        let unconf_44 = DetailLeptonStop::from_snapshot(false, true, owner, Some((44, Duration::ZERO)), None);
        let (_, texts_re_unconf, delay_re_unconf, _, _) = run_detail(&mut bp, &visit, "detail", unconf_44, screen, 1.0, false, false, vec![]);
        assert!(texts_re_unconf.iter().any(|s| s == t!("Not confirmed")));
        assert!(!texts_re_unconf.iter().any(|s| s == t!("Stop")));
        assert_eq!(delay_re_unconf, Duration::MAX);

        // 6. In-game suppresses Stop and timeout repaint even if snapshot carried Ready/Pending.
        bp.surface = super::super::PictureSurface::Drawer;
        let (r_ig, texts_ig, delay_ig, _, _) = run_detail(&mut bp, &visit, "detail", pending_44, screen, 1.0, false, false, vec![]);
        assert_eq!(r_ig.ready_stop_launch, None);
        assert!(texts_ig.iter().any(|s| s == t!("Running")));
        assert!(!texts_ig.iter().any(|s| s == t!("Stop")));
        assert!(!texts_ig.iter().any(|s| s == t!("Stopping…")));
        assert_eq!(delay_ig, Duration::MAX);
        bp.surface = super::super::PictureSurface::Launcher;

        // 7. Narrow widths & HiDPI scales wrap buttons and keep all three states readable.
        for (width, scale) in [(260.0, 1.0), (360.0, 1.42), (320.0, 1.5)] {
            let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 720.0));
            let (r_s, texts_s, _, _, _) = run_detail(&mut bp, &visit, "detail", ready_44, narrow, scale, false, false, vec![]);
            assert!(r_s.height.is_finite() && r_s.height > 0.0);
            assert!(texts_s.iter().any(|s| s == t!("Stop")));
            // Drain any viewport-resize repaint before checking exact Pending/Unconfirmed delays.
            let _ = run_detail(&mut bp, &visit, "detail", ready_44, narrow, scale, false, false, vec![]);
            let _ = run_detail(&mut bp, &visit, "detail", ready_44, narrow, scale, false, false, vec![]);
            let (_, texts_p, delay_p, _, _) = run_detail(&mut bp, &visit, "detail", pending_44, narrow, scale, false, false, vec![]);
            assert!(texts_p.iter().any(|s| s == t!("Stopping…")));
            assert!(delay_p > Duration::ZERO && delay_p <= Duration::from_secs(5));
            let (_, texts_u, delay_u, _, _) = run_detail(&mut bp, &visit, "detail", unconf_44, narrow, scale, false, false, vec![]);
            assert!(texts_u.iter().any(|s| s == t!("Not confirmed")));
            assert_eq!(delay_u, Duration::MAX);
        }
    }
}
