//! Steam Play compatibility tools on Linux (Proton and friends): which ones
//! are installed, which one a game is set to use, and the Steam Linux
//! Runtime a tool asks to run inside. Read from the Steam install, the same
//! files Steam itself uses.

use model::AppId;
use std::path::{Path, PathBuf};

const PROTON_EXPERIMENTAL: AppId = 1_493_710;
const PROTON_EXPERIMENTAL_ARM64: AppId = 4_427_310;
const PROTON_11: AppId = 4_628_710;
const PROTON_11_ARM64: AppId = 4_628_740;
const STEAMRT4_ARM64: AppId = 4_185_400;

#[derive(Debug, Clone, PartialEq)]
pub struct CompatTool {
    /// Original Proton appmanifest ID. Custom registrations have no app ID.
    pub app_id: Option<AppId>,
    /// Internal name, as in config.vdf's CompatToolMapping (`proton_11`,
    /// `GE-Proton10-34`, `proton-cachyos-native`).
    pub name: String,
    /// Name to show (`Proton 11.0`).
    pub display: String,
    /// Folder holding the `proton` script.
    pub dir: PathBuf,
    /// Steam Linux Runtime app the tool asks to run inside (toolmanifest.vdf
    /// `require_tool_appid`), if any.
    pub runtime_app: Option<AppId>,
}

struct ResolvedCommandline {
    exe: PathBuf,
    template_args: Vec<String>,
    explicit: bool,
}

impl CompatTool {
    fn resolve_commandline_spec(&self) -> Option<ResolvedCommandline> {
        if self.dir.as_os_str().is_empty() || !self.dir.is_dir() {
            return None;
        }
        if let Some(entry) = self.compatibilitytool_entry() {
            return resolve_tool_entry_commandline_spec(&self.dir, &entry);
        }
        let manifest_path = self.dir.join("toolmanifest.vdf");
        if std::fs::symlink_metadata(&manifest_path).is_ok() {
            let manifest = read_vdf_checked(&manifest_path)?;
            let body = manifest.obj("manifest")?;
            if let Some(val) = body.get("commandline") {
                let (exe, template_args) = resolve_commandline(&self.dir, val.as_str()?)?;
                return Some(ResolvedCommandline {
                    exe,
                    template_args,
                    explicit: true,
                });
            }
        }
        let proton = resolve_tool_executable(&self.dir, "proton")?;
        Some(ResolvedCommandline {
            exe: proton,
            template_args: Vec::new(),
            explicit: false,
        })
    }

    /// Resolve this tool's declared executable and template arguments from
    /// `compatibilitytool.vdf`, `toolmanifest.vdf`, or the classic `proton`
    /// script strictly within `self.dir`.
    pub fn commandline(&self) -> Option<(PathBuf, Vec<String>)> {
        let spec = self.resolve_commandline_spec()?;
        Some((spec.exe, spec.template_args))
    }

    /// Expand this tool's validated `compatibilitytool.vdf` / `toolmanifest.vdf`
    /// `commandline` template into `(executable, argv)` using `verb` and
    /// appending `target_args`.
    ///
    /// - Templates containing `%verb%` (case-insensitive, standalone or embedded
    ///   such as `--verb=%verb%`) substitute `verb` in place before appending
    ///   `target_args`.
    /// - Explicit `commandline` templates without `%verb%` (for example
    ///   `"/bin/lepton-armada --android"`) preserve their declared flags verbatim
    ///   without injecting `waitforexitandrun`.
    /// - Classic Proton layouts without an explicit `commandline` fall back to
    ///   `[verb, target_args...]`.
    /// - Fails closed (`None`) on control/NUL characters in `verb`, NUL bytes in
    ///   `target_args`, empty `verb` when a verb is required, or unsafe/invalid
    ///   tool manifests.
    pub fn build_command_argv(
        &self,
        verb: &str,
        target_args: &[String],
    ) -> Option<(PathBuf, Vec<String>)> {
        if target_args.iter().any(|arg| arg.contains('\0')) {
            return None;
        }
        let (exe, mut argv) = self.expand_commandline_prefix(verb)?;
        argv.extend(target_args.iter().cloned());
        Some((exe, argv))
    }

    /// Lossless `OsString` variant of [`CompatTool::build_command_argv`] for
    /// callers passing arbitrary filesystem paths on Unix/Linux.
    pub fn build_command_argv_os(
        &self,
        verb: &str,
        target_args: &[std::ffi::OsString],
    ) -> Option<(PathBuf, Vec<std::ffi::OsString>)> {
        if target_args
            .iter()
            .any(|arg| arg.to_string_lossy().contains('\0'))
        {
            return None;
        }
        let (exe, prefix) = self.expand_commandline_prefix(verb)?;
        let mut argv: Vec<std::ffi::OsString> =
            Vec::with_capacity(prefix.len() + target_args.len());
        argv.extend(prefix.into_iter().map(std::ffi::OsString::from));
        argv.extend(target_args.iter().cloned());
        Some((exe, argv))
    }

    fn expand_commandline_prefix(&self, verb: &str) -> Option<(PathBuf, Vec<String>)> {
        if verb.chars().any(char::is_control) {
            return None;
        }
        let spec = self.resolve_commandline_spec()?;
        let mut argv = Vec::with_capacity(spec.template_args.len() + 1);
        if !spec.explicit {
            if verb.is_empty() {
                return None;
            }
            argv.push(verb.to_owned());
            return Some((spec.exe, argv));
        }
        for token in &spec.template_args {
            let (expanded, replaced) = replace_verb_placeholder(token, verb);
            if replaced && verb.is_empty() {
                return None;
            }
            argv.push(expanded);
        }
        Some((spec.exe, argv))
    }

    /// Lowercased, deduplicated `from_oslist` entries declared by this tool in
    /// `compatibilitytool.vdf` (or `toolmanifest.vdf`), if any.
    pub fn from_oslist(&self) -> Vec<String> {
        let mut out = Vec::new();
        let push_raw = |raw: &str, out: &mut Vec<String>| {
            for os in raw.split(|c: char| c.is_whitespace() || c == ',') {
                let trimmed = os.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let lower = trimmed.to_ascii_lowercase();
                if !out.iter().any(|existing| existing == &lower) {
                    out.push(lower);
                }
            }
        };
        if let Some(entry) = self.compatibilitytool_entry()
            && let Some(raw) = entry.str("from_oslist")
        {
            push_raw(raw, &mut out);
        }
        if out.is_empty()
            && !self.dir.as_os_str().is_empty()
            && let Some(manifest) = read_vdf_checked(&self.dir.join("toolmanifest.vdf"))
            && let Some(raw) = manifest.obj("manifest").and_then(|m| m.str("from_oslist"))
        {
            push_raw(raw, &mut out);
        }
        out
    }

    /// True when this compatibility tool targets Android apps/packages (such as
    /// `lepton_armada` via `from_oslist "android"`, `--android` commandline flag,
    /// or tool identity).
    pub fn is_android_runtime(&self) -> bool {
        let oslist = self.from_oslist();
        if oslist.iter().any(|os| os == "android") {
            return true;
        }
        if let Some((_, args)) = self.commandline()
            && args.iter().any(|arg| {
                let lower = arg.to_ascii_lowercase();
                lower == "--android" || lower.starts_with("--android=")
            })
        {
            return true;
        }
        if is_lepton_tool_name(&self.name) {
            return true;
        }
        oslist.is_empty() && has_ascii_token(&self.name, "android")
    }

    /// Whether this compatibility tool should wrap `target`.
    ///
    /// - Android packages (`.apk`, `.xapk`, `.apkm`, `.apks`) are accepted only
    ///   by Android runtimes (e.g. `lepton_armada`), never by Windows Proton.
    /// - Windows executables (`.exe`/`.bat`/`.cmd`/`.msi`/`.com` or PE `MZ`)
    ///   are accepted when the tool supports Windows (declared `from_oslist`
    ///   includes `"windows"`, or non-Android default).
    /// - Other non-Windows targets (e.g. Android launch entries or custom
    ///   native-engine targets) are accepted when an explicit compatibility tool
    ///   is configured (`explicit_tool == true`).
    pub fn supports_target(&self, target: &Path, explicit_tool: bool) -> bool {
        if target.as_os_str().is_empty() {
            return false;
        }
        if is_android_package(target) {
            return self.is_android_runtime();
        }
        if is_windows_executable(target) {
            let oslist = self.from_oslist();
            if !oslist.is_empty() {
                return oslist.iter().any(|os| os == "windows");
            }
            return !self.is_android_runtime();
        }
        explicit_tool
    }

    /// Executable script/binary path for launching this compatibility tool.
    /// Resolves the validated `commandline` binary from `compatibilitytool.vdf`
    /// or `toolmanifest.vdf` when present (e.g. `lepton_armada`, `luxtorpeda`),
    /// falling back to `self.dir.join("proton")` for classic Proton tools.
    pub fn script(&self) -> PathBuf {
        self.commandline()
            .map(|(exe, _)| exe)
            .unwrap_or_else(|| self.dir.join("proton"))
    }

    pub fn is_arm64(&self) -> bool {
        self.arm64()
    }

    /// True when this tool was discovered inside a Wine Cellar directory.
    pub fn is_wine_cellar(&self) -> bool {
        self.app_id.is_none()
            && self.dir.components().any(|c| {
                c.as_os_str().to_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("wine-cellar") || s.eq_ignore_ascii_case("winecellar")
                })
            })
    }

    fn compatibilitytool_entry(&self) -> Option<vdf::Obj> {
        let canon_self = std::fs::canonicalize(&self.dir).ok()?;
        for candidate_folder in self.dir.ancestors().take(3) {
            let vdf_path = candidate_folder.join("compatibilitytool.vdf");
            let Some(doc) = read_vdf_checked(&vdf_path) else {
                continue;
            };
            let Some(tools) = doc.obj("compatibilitytools").and_then(|c| c.obj("compat_tools")) else {
                continue;
            };
            for (name, v) in tools.iter() {
                if !name.eq_ignore_ascii_case(&self.name) {
                    continue;
                }
                let entry = v.as_obj()?;
                let raw_install = match entry.get("install_path") {
                    None => None,
                    Some(v) => Some(v.as_str()?),
                };
                let resolved = resolve_install_dir(candidate_folder, raw_install)?;
                if std::fs::canonicalize(&resolved).ok().as_ref() == Some(&canon_self) {
                    return Some(entry.clone());
                }
            }
        }
        None
    }

    fn arm64(&self) -> bool {
        match self.app_id {
            Some(PROTON_EXPERIMENTAL_ARM64 | PROTON_11_ARM64) => return true,
            Some(PROTON_EXPERIMENTAL | PROTON_11) => return false,
            _ => {}
        }
        self.runtime_app == Some(STEAMRT4_ARM64)
            || [&self.name, &self.display].iter().any(|s| {
                let s = s.to_ascii_lowercase();
                s.contains("arm64") || s.contains("aarch64")
            })
            || self.dir.join("files/bin-arm64/wine").is_file()
            || self.dir.join("files/lib/wine/aarch64-unix").is_dir()
    }
}

fn read_vdf(path: &Path) -> Option<vdf::Obj> {
    let bytes = std::fs::read(path).ok()?;
    let text = crate::steam_settings::decode_vdf_lossy(&bytes)?;
    vdf::parse(&text).ok()
}

fn read_vdf_checked(path: &Path) -> Option<vdf::Obj> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || crate::is_symlink_or_reparse(&meta) {
        return None;
    }
    read_vdf(path)
}

fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.contains("..")
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
}

/// Resolve `install_path` from `compatibilitytool.vdf` strictly inside `folder`.
/// Accepts absent, `"."`, `"./"`, or safe relative subpaths without `..`,
/// drive prefixes, backslashes, or symlinks escaping `folder`.
fn resolve_install_dir(folder: &Path, raw: Option<&str>) -> Option<PathBuf> {
    let folder_meta = std::fs::symlink_metadata(folder).ok()?;
    if !folder_meta.is_dir() || crate::is_symlink_or_reparse(&folder_meta) {
        return None;
    }
    let dir = match raw {
        None | Some(".") | Some("./") => folder.to_path_buf(),
        Some(sub) => {
            if sub.is_empty()
                || sub.trim() != sub
                || sub.starts_with('/')
                || sub.contains(['\\', ':', '\0'])
                || sub.chars().any(char::is_control)
            {
                return None;
            }
            let rel = sub.strip_prefix("./").unwrap_or(sub).trim_end_matches('/');
            if rel.is_empty() {
                return None;
            }
            let mut cur = folder.to_path_buf();
            for seg in rel.split('/') {
                if !crate::is_valid_folder_name(seg) {
                    return None;
                }
                cur.push(seg);
                let meta = std::fs::symlink_metadata(&cur).ok()?;
                if !meta.is_dir() || crate::is_symlink_or_reparse(&meta) {
                    return None;
                }
            }
            cur
        }
    };
    let canon_folder = std::fs::canonicalize(folder).ok()?;
    let canon_dir = std::fs::canonicalize(&dir).ok()?;
    if !canon_dir.starts_with(&canon_folder) || !canon_dir.is_dir() {
        return None;
    }
    Some(dir)
}

/// Resolve a tool-relative executable path strictly inside `dir`.
///
/// Steam's `compatibilitytool.vdf` and `toolmanifest.vdf` `commandline` entries
/// prefix tool-relative binaries with a single `/` (e.g. `"/proton %verb%"`,
/// `"/lepton %verb%"`, `"/bin/lepton %verb%"`, `"/luxtorpeda %verb%"`) or omit
/// the leading slash (`"lepton %verb%"`, `"./lepton %verb%"`). Any traversal
/// (`..`), backslash, drive prefix, host-root escape, dangling/escaping symlink,
/// or non-file target is strictly rejected.
fn resolve_tool_executable(dir: &Path, raw_exe: &str) -> Option<PathBuf> {
    if raw_exe.is_empty()
        || raw_exe.starts_with("//")
        || raw_exe.ends_with('/')
        || raw_exe.contains(['\\', ':', '\0'])
        || raw_exe.chars().any(char::is_control)
    {
        return None;
    }
    if raw_exe.len() >= 2 && raw_exe.starts_with('%') && raw_exe.ends_with('%') {
        return None;
    }
    let rel = raw_exe
        .strip_prefix('/')
        .or_else(|| raw_exe.strip_prefix("./"))
        .unwrap_or(raw_exe);
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let segments: Vec<&str> = rel.split('/').collect();
    if segments.is_empty() || segments.iter().any(|seg| !crate::is_valid_folder_name(seg)) {
        return None;
    }

    let mut cur = dir.to_path_buf();
    for &seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if !meta.is_dir() || crate::is_symlink_or_reparse(&meta) {
            return None;
        }
    }
    cur.push(segments[segments.len() - 1]);

    // Ensure canonical resolution stays strictly inside `dir` and points to a
    // regular file: internal relative symlinks within `dir` are allowed, while
    // symlinks escaping `dir` or dangling symlinks are strictly rejected.
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    let canon_exe = std::fs::canonicalize(&cur).ok()?;
    if !canon_exe.starts_with(&canon_dir) || !canon_exe.is_file() {
        return None;
    }
    Some(cur)
}

/// Parse and validate a `commandline` string from `compatibilitytool.vdf` or
/// `toolmanifest.vdf`, returning `(executable_path, template_args)`.
fn resolve_commandline(dir: &Path, raw: &str) -> Option<(PathBuf, Vec<String>)> {
    if raw.trim().is_empty() {
        return None;
    }
    let tokens = tokenize_launch_options(raw).ok()?;
    let (first, rest) = tokens.split_first()?;
    let exe = resolve_tool_executable(dir, &first.value)?;
    let args = rest.iter().map(|t| t.value.clone()).collect();
    Some((exe, args))
}

fn replace_verb_placeholder(token: &str, verb: &str) -> (String, bool) {
    const NEEDLE: &str = "%verb%";
    let lower = token.to_ascii_lowercase();
    if !lower.contains(NEEDLE) {
        return (token.to_owned(), false);
    }
    let mut out = String::with_capacity(token.len() + verb.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(NEEDLE) {
        let start = cursor + rel;
        out.push_str(&token[cursor..start]);
        out.push_str(verb);
        cursor = start + NEEDLE.len();
    }
    out.push_str(&token[cursor..]);
    (out, true)
}

fn is_lepton_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "lepton"
        || lower == "lepton_armada"
        || lower.starts_with("lepton_")
        || lower.starts_with("lepton-")
}

fn has_ascii_token(haystack: &str, needle_lower: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case(needle_lower))
}

/// True when `path` refers to an Android package file (`.apk`, `.xapk`, `.apkm`, `.apks`).
pub fn is_android_package(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("apk")
                || ext.eq_ignore_ascii_case("xapk")
                || ext.eq_ignore_ascii_case("apkm")
                || ext.eq_ignore_ascii_case("apks")
        })
}

/// True when `path` is a Windows executable by extension (`.exe`, `.bat`,
/// `.cmd`, `.msi`, `.com`) or by PE `"MZ"` header on a regular non-symlink file.
pub fn is_windows_executable(path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("exe")
            || ext.eq_ignore_ascii_case("bat")
            || ext.eq_ignore_ascii_case("cmd")
            || ext.eq_ignore_ascii_case("msi")
            || ext.eq_ignore_ascii_case("com")
    }) {
        return true;
    }
    if is_android_package(path) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || crate::is_symlink_or_reparse(&meta) {
        return false;
    }
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
        .is_ok()
        && &head == b"MZ"
}

fn resolve_tool_entry_commandline_spec(
    dir: &Path,
    tool_obj: &vdf::Obj,
) -> Option<ResolvedCommandline> {
    // 1. Explicit `commandline` in `compatibilitytool.vdf` takes precedence;
    //    if present it must parse and resolve cleanly (fail closed).
    if let Some(val) = tool_obj.get("commandline") {
        let (exe, template_args) = resolve_commandline(dir, val.as_str()?)?;
        return Some(ResolvedCommandline {
            exe,
            template_args,
            explicit: true,
        });
    }
    // 2. Otherwise inspect `<dir>/toolmanifest.vdf` if present on disk.
    let manifest_path = dir.join("toolmanifest.vdf");
    if std::fs::symlink_metadata(&manifest_path).is_ok() {
        let manifest = read_vdf_checked(&manifest_path)?;
        let body = manifest.obj("manifest")?;
        if let Some(val) = body.get("commandline") {
            let (exe, template_args) = resolve_commandline(dir, val.as_str()?)?;
            return Some(ResolvedCommandline {
                exe,
                template_args,
                explicit: true,
            });
        }
    }
    // 3. Classic Proton / GE-Proton / Wine Cellar layout without explicit `commandline`.
    let proton = resolve_tool_executable(dir, "proton")?;
    Some(ResolvedCommandline {
        exe: proton,
        template_args: Vec::new(),
        explicit: false,
    })
}

fn resolve_tool_entry_commandline(dir: &Path, tool_obj: &vdf::Obj) -> Option<(PathBuf, Vec<String>)> {
    let spec = resolve_tool_entry_commandline_spec(dir, tool_obj)?;
    Some((spec.exe, spec.template_args))
}

fn runtime_of(dir: &Path) -> Option<AppId> {
    let m = read_vdf_checked(&dir.join("toolmanifest.vdf"))?;
    m.obj("manifest")?.u64("require_tool_appid").map(|v| v as AppId)
}

// Text only. Never use a translated label or install folder to infer
// a registration key, host architecture or launch preference.
fn display_label(name: &str, fallback: &str, arm64: bool) -> String {
    let name = name.trim();
    let label = if name.is_empty() { fallback } else { name };
    let lower = label.to_ascii_lowercase();
    if arm64 && !lower.contains("arm64") && !lower.contains("aarch64") {
        format!("{label} (ARM64)")
    } else {
        label.to_string()
    }
}

/// Candidate directories for custom Steam Play compatibility tools and Wine Cellar.
fn compat_tool_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.join("compatibilitytools.d")];
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        });
    if let Some(base) = data_home {
        dirs.push(base.join("wine-cellar"));
        dirs.push(base.join("Steam").join("compatibilitytools.d"));
    }
    dirs.push(PathBuf::from("/usr/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/local/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/share/wine-cellar"));
    let mut unique = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if !unique.iter().any(|existing| existing == &dir) {
            unique.push(dir);
        }
    }
    unique
}

/// Every installed tool: Valve's Proton apps in the Steam libraries, then
/// custom tools in `compatibilitytools.d` and Wine Cellar directories.
pub fn compat_tools(root: &Path) -> Vec<CompatTool> {
    compat_tools_in(root, compat_tool_dirs(root))
}

fn compat_tools_in(root: &Path, dirs: impl IntoIterator<Item = PathBuf>) -> Vec<CompatTool> {
    let mut out = Vec::new();
    for lib in crate::library_folders(root).unwrap_or_default() {
        let apps = lib.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&apps) else { continue };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().to_string();
            if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
                continue;
            }
            let Some(m) = read_vdf(&e.path()) else { continue };
            let Some(state) = m.obj("AppState") else { continue };
            let name = state.str("name").unwrap_or_default();
            let app_id = state.u64("appid").and_then(|id| AppId::try_from(id).ok())
                .or_else(|| file.strip_prefix("appmanifest_")?.strip_suffix(".acf")?.parse().ok());
            let internal = match app_id {
                Some(PROTON_EXPERIMENTAL | PROTON_EXPERIMENTAL_ARM64) => "proton_experimental".to_string(),
                Some(PROTON_11 | PROTON_11_ARM64) => "proton_11".to_string(),
                _ => match valve_internal_name(name) {
                    Some(n) => n,
                    None => continue,
                },
            };
            let Some(installdir) = state.str("installdir").filter(|s| crate::is_valid_folder_name(s)) else { continue };
            let dir = apps.join("common").join(installdir);
            if dir.join("proton").is_file() {
                let mut tool = CompatTool { app_id, name: internal, display: name.to_string(), runtime_app: runtime_of(&dir), dir };
                // Steam's ARM keys use two different separators. Keep the x86
                // keys intact so explicit selections survive a second install.
                let native_arm = tool.is_arm64();
                if native_arm {
                    if tool.name == "proton_experimental" {
                        tool.name = "proton-experimental-arm64".into();
                    } else {
                        tool.name.push_str("-arm64");
                    }
                }
                tool.display = display_label(name, &tool.name, native_arm);
                out.push(tool);
            }
        }
    }
    for base in dirs {
        let Ok(entries) = std::fs::read_dir(&base) else { continue };
        for e in entries.flatten() {
            let folder = e.path();
            let Some(folder_name) = folder.file_name().and_then(|n| n.to_str()).filter(|n| crate::is_valid_folder_name(n)).map(str::to_owned) else {
                continue;
            };
            let vdf_path = folder.join("compatibilitytool.vdf");
            if let Some(m) = read_vdf_checked(&vdf_path) {
                let Some(tools) = m.obj("compatibilitytools").and_then(|c| c.obj("compat_tools")) else { continue };
                for (name, v) in tools.iter() {
                    if !is_valid_tool_name(name) {
                        continue;
                    }
                    let Some(t) = v.as_obj() else { continue };
                    let raw_install = match t.get("install_path") {
                        None => None,
                        Some(v) => match v.as_str() {
                            Some(s) => Some(s),
                            None => continue,
                        },
                    };
                    let Some(dir) = resolve_install_dir(&folder, raw_install) else { continue };
                    if resolve_tool_entry_commandline(&dir, t).is_none()
                        || out.iter().any(|x: &CompatTool| x.name.eq_ignore_ascii_case(name))
                    {
                        continue;
                    }
                    let mut tool = CompatTool {
                        app_id: None,
                        name: name.to_string(),
                        display: String::new(),
                        runtime_app: runtime_of(&dir),
                        dir,
                    };
                    let native_arm = tool.arm64();
                    let raw_display = t
                        .str("display_name")
                        .filter(|s| !s.chars().any(char::is_control))
                        .unwrap_or_default();
                    tool.display = display_label(raw_display, name, native_arm);
                    out.push(tool);
                }
            } else if std::fs::symlink_metadata(&vdf_path).is_err()
                && folder
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir() && !crate::is_symlink_or_reparse(&m))
                && resolve_tool_executable(&folder, "proton").is_some()
                && !out.iter().any(|x: &CompatTool| x.name.eq_ignore_ascii_case(&folder_name))
            {
                let mut tool = CompatTool {
                    app_id: None,
                    name: folder_name.clone(),
                    display: String::new(),
                    runtime_app: runtime_of(&folder),
                    dir: folder,
                };
                let native_arm = tool.arm64();
                tool.display = display_label(&folder_name, &folder_name, native_arm);
                out.push(tool);
            }
        }
    }
    out
}

/// Steam's internal name for one of its own Proton apps, from the app name:
/// "Proton 11.0" -> proton_11, "Proton - Experimental" -> proton_experimental,
/// "Proton 9.0 (Beta)" -> proton_9, "Proton Hotfix" -> proton_hotfix.
fn valve_internal_name(app_name: &str) -> Option<String> {
    let rest = app_name.strip_prefix("Proton")?.trim();
    let lower = rest.trim_start_matches('-').trim().to_lowercase();
    if lower.starts_with("experimental") {
        return Some("proton_experimental".into());
    }
    if lower.starts_with("hotfix") {
        return Some("proton_hotfix".into());
    }
    let major: String = lower.chars().take_while(|c| c.is_ascii_digit()).collect();
    if major.is_empty() {
        return None;
    }
    // Proton 3.x and 4.x used dotted names (proton_316, proton_411).
    let minor: String = lower[major.len()..].trim_start_matches('.').chars().take_while(|c| c.is_ascii_digit()).collect();
    match major.parse::<u32>() {
        Ok(m) if m < 5 && !minor.is_empty() => Some(format!("proton_{major}{minor}")),
        _ => Some(format!("proton_{major}")),
    }
}

/// The tool set for `app` in Steam / Armada Control (`config.vdf`
/// `CompatToolMapping`, read-only), and whether it was chosen for this game
/// specifically (`false` = the global `"0"` default for all games).
pub fn mapped_tool(root: &Path, app: AppId) -> Option<(String, bool)> {
    let cfg = read_vdf(&root.join("config").join("config.vdf"))?;
    let map = cfg.path(&["InstallConfigStore", "Software", "Valve", "Steam", "CompatToolMapping"])?;
    let name_of = |key: &str| {
        map.obj(key)
            .and_then(|o| o.str("name"))
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
    };
    name_of(&app.to_string()).map(|n| (n, true)).or_else(|| name_of("0").map(|n| (n, false)))
}

/// Whether the player forced a tool on this game in Steam (e.g. Proton for
/// a game that also has a Linux version).
pub fn forced_tool(root: &Path, app: AppId) -> bool {
    app != 0 && mapped_tool(root, app).is_some_and(|(_, own)| own)
}

/// The tool to run `app` with: its own choice in Steam, else Steam's
/// default, else the best installed Proton (Experimental, then the newest).
pub fn tool_for(root: &Path, app: AppId) -> Option<CompatTool> {
    let tools = compat_tools(root);
    let mapped = mapped_tool(root, app);
    select_tool(tools, mapped.as_ref().map(|(name, _)| name.as_str()), cfg!(target_arch = "aarch64"))
}

/// Look up the exact registration first, including a user's custom tool.
pub fn named_tool(root: &Path, name: &str) -> Option<CompatTool> {
    find_tool(&compat_tools(root), name).cloned()
}

/// Find the preferred installed Android compatibility runtime (preferring
/// `lepton_armada`, then any other discovered Android runtime).
pub fn android_tool(root: &Path) -> Option<CompatTool> {
    select_android_tool(compat_tools(root))
}

fn select_android_tool(tools: Vec<CompatTool>) -> Option<CompatTool> {
    if let Some(lepton) = find_tool(&tools, "lepton_armada") {
        return Some(lepton.clone());
    }
    tools.into_iter().find(CompatTool::is_android_runtime)
}

fn arm64_alias_app_id(name: &str) -> Option<AppId> {
    // Only map explicit ARM64 key variants (written by Steam or Armada Control);
    // never collapse x86 keys like `proton_11` or `proton_experimental` onto ARM64.
    match name.to_ascii_lowercase().as_str() {
        "proton11_arm64" | "proton_11_arm64" | "proton-11-arm64" | "proton_11-arm64" => Some(PROTON_11_ARM64),
        "proton_experimental_arm64"
        | "proton_experimental-arm64"
        | "proton-experimental-arm64"
        | "protonexperimental_arm64" => Some(PROTON_EXPERIMENTAL_ARM64),
        _ => None,
    }
}

fn find_tool<'a>(tools: &'a [CompatTool], name: &str) -> Option<&'a CompatTool> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    tools.iter().find(|t| t.name.eq_ignore_ascii_case(name)).or_else(|| {
        let id = arm64_alias_app_id(name).or_else(|| name.parse().ok())?;
        tools.iter().find(|t| t.app_id == Some(id))
    })
}

fn is_auto_proton_candidate(tool: &CompatTool) -> bool {
    if tool.is_android_runtime() {
        return false;
    }
    if tool.app_id.is_some() || tool.dir.as_os_str().is_empty() || !tool.dir.is_dir() {
        return true;
    }
    if let Some(entry) = tool.compatibilitytool_entry()
        && let Some(from_os) = entry.str("from_oslist")
        && !from_os
            .split(|c: char| c.is_whitespace() || c == ',')
            .any(|os| os.eq_ignore_ascii_case("windows"))
    {
        return false;
    }
    resolve_tool_executable(&tool.dir, "proton").is_some()
}

fn select_tool(tools: Vec<CompatTool>, mapped: Option<&str>, arm64: bool) -> Option<CompatTool> {
    if let Some(t) = mapped.and_then(|name| find_tool(&tools, name)) {
        return Some(t.clone());
    }
    // Only the automatic choice prefers the host architecture and limits itself
    // to Proton-capable Windows tools so Android/native-engine tools (such as
    // `lepton_armada` or `luxtorpeda`) never hijack default Windows launches.
    let rank = |t: &CompatTool| {
        let native = t.is_arm64() == arm64;
        if matches!(t.name.as_str(), "proton_experimental" | "proton-experimental-arm64") {
            return (native, 2, 0);
        }
        let name = t.name.strip_suffix("-arm64").unwrap_or(&t.name);
        let n: u32 = name.strip_prefix("proton_").and_then(|v| v.parse().ok()).unwrap_or(0);
        (native, u8::from(n > 0), n)
    };
    tools
        .into_iter()
        .filter(is_auto_proton_candidate)
        .max_by_key(rank)
}

/// Install folder of any app (e.g. a Steam Linux Runtime), from its
/// appmanifest in whichever library holds it.
pub fn app_dir(root: &Path, app: AppId) -> Option<PathBuf> {
    crate::library_folders(root).unwrap_or_default().into_iter().find_map(|lib| {
        let apps = lib.join("steamapps");
        let m = read_vdf(&apps.join(format!("appmanifest_{app}.acf")))?;
        let installdir = m.obj("AppState")?.str("installdir").filter(|s| crate::is_valid_folder_name(s))?;
        let dir = apps.join("common").join(installdir);
        dir.is_dir().then_some(dir)
    })
}

/// The game's Proton prefix folder, `<library>/steamapps/compatdata/<app>`
/// (Steam keeps it in the library the game is installed in).
pub fn compat_data(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let leaf = install_dir.file_name()?.to_str()?;
    if !crate::is_valid_folder_name(leaf) {
        return None;
    }
    if !install_dir.components().all(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir | std::path::Component::Normal(_))) {
        return None;
    }
    let common = install_dir.parent()?;
    let steamapps = common.parent()?;
    Some(steamapps.join("compatdata").join(app.to_string()))
}

/// The game's Wine/Proton prefix folder (`<library>/steamapps/compatdata/<app>/pfx`),
/// falling back to `compatdata/<app>` if `pfx` doesn't exist yet, when either
/// exists on disk.
pub fn prefix_dir(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let data = compat_data(install_dir, app)?;
    let pfx = data.join("pfx");
    if pfx.is_dir() {
        Some(pfx)
    } else if data.is_dir() {
        Some(data)
    } else {
        None
    }
}

/// The Windows user folder inside a game's Proton prefix, where its saves
/// go (`…/pfx/drive_c/users/steamuser`).
///
/// Resolves deterministically pre-launch as soon as the game's library
/// `steamapps` directory (or `compatdata/<app>`) exists, so initial Steam Cloud
/// downloads can stage saves before Proton initializes the prefix on first run.
pub fn prefix_user_dir(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let data = compat_data(install_dir, app)?;
    let dir = data.join("pfx").join("drive_c").join("users").join("steamuser");
    if dir.is_dir() {
        return Some(dir);
    }
    let steamapps = data.parent()?.parent()?;
    (data.is_dir() || steamapps.is_dir()).then_some(dir)
}

/// Errors returned when parsing or mutating `%command%` launch options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOptionsError {
    /// Input contains a NUL byte or disallowed control character (such as `\n` or `\r`).
    NullOrControlChar,
    /// Input ended with an unmatched single or double quote.
    UnclosedQuote(char),
    /// Input ended with a trailing unquoted backslash escape.
    TrailingEscape,
    /// Environment variable name is not a valid POSIX identifier (`[A-Za-z_][A-Za-z0-9_]*`).
    InvalidEnvName(String),
    /// Wrapper token is empty, contains disallowed control characters, or is `%command%`.
    InvalidWrapperToken,
    /// Wrapper layer template omitted the required `%command%` placeholder.
    MissingCommandPlaceholder,
}

impl std::fmt::Display for LaunchOptionsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NullOrControlChar => f.write_str("launch options contain NUL or control character"),
            Self::UnclosedQuote(q) => write!(f, "launch options contain unclosed quote ({q})"),
            Self::TrailingEscape => f.write_str("launch options end with an incomplete escape"),
            Self::InvalidEnvName(name) => write!(f, "invalid environment variable name: {name:?}"),
            Self::InvalidWrapperToken => f.write_str("invalid wrapper token"),
            Self::MissingCommandPlaceholder => {
                f.write_str("wrapper layer template must contain %command%")
            }
        }
    }
}

impl std::error::Error for LaunchOptionsError {}

/// Structured Steam `%command%` launch options supporting lossless round-trip
/// parsing, wrapper injection/stripping, multi-layer `%command%` composition,
/// and arbitrary Steam-parity (non-7-word) wrappers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Leading `NAME=value` environment assignments before the wrapper command / `%command%`.
    pub env: Vec<(String, String)>,
    /// Wrapper command argv tokens before `%command%` (supports arbitrary custom wrappers).
    pub wrapper: Vec<String>,
    /// Game arguments after `%command%` (or all tokens when `%command%` is absent).
    pub args: Vec<String>,
}

struct LexToken {
    value: String,
    unquoted_eq: Option<usize>,
}

fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn has_forbidden_control(s: &str) -> bool {
    s.chars().any(|c| c == '\0' || (c.is_control() && c != '\t'))
}

fn tokenize_launch_options(raw: &str) -> Result<Vec<LexToken>, LaunchOptionsError> {
    if has_forbidden_control(raw) {
        return Err(LaunchOptionsError::NullOrControlChar);
    }
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut unquoted_eq: Option<usize> = None;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    match chars.peek().copied() {
                        Some(next @ ('"' | '\\' | '$' | '`')) => {
                            chars.next();
                            cur.push(next);
                        }
                        None => return Err(LaunchOptionsError::UnclosedQuote('"')),
                        Some(_) => cur.push('\\'),
                    }
                } else {
                    cur.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_token = true;
                }
                '\\' => {
                    let Some(next) = chars.next() else {
                        return Err(LaunchOptionsError::TrailingEscape);
                    };
                    cur.push(next);
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token {
                        tokens.push(LexToken {
                            value: std::mem::take(&mut cur),
                            unquoted_eq: unquoted_eq.take(),
                        });
                        has_token = false;
                    }
                }
                _ => {
                    if c == '=' && unquoted_eq.is_none() {
                        unquoted_eq = Some(cur.len());
                    }
                    cur.push(c);
                    has_token = true;
                }
            },
        }
    }

    if let Some(q) = quote {
        return Err(LaunchOptionsError::UnclosedQuote(q));
    }
    if has_token {
        tokens.push(LexToken {
            value: cur,
            unquoted_eq,
        });
    }
    Ok(tokens)
}

fn is_safe_bare_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-+:,@%=".contains(&b))
}

fn quote_shell_word_force(s: &str) -> String {
    if !s.contains('"') && !s.contains('\\') && !s.contains('$') && !s.contains('`') {
        return format!("\"{s}\"");
    }
    if !s.contains('\'') {
        return format!("'{s}'");
    }
    let mut out = String::with_capacity(s.len() + 8);
    out.push('"');
    for c in s.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn quote_shell_word(s: &str) -> String {
    if s.is_empty() {
        return "\"\"".to_owned();
    }
    if is_safe_bare_token(s) {
        return s.to_owned();
    }
    quote_shell_word_force(s)
}

fn format_word(word: &str, protect_env_assignment: bool) -> String {
    if word.is_empty() {
        return "\"\"".to_owned();
    }
    if protect_env_assignment
        && word
            .split_once('=')
            .is_some_and(|(key, _)| is_valid_env_name(key))
    {
        return quote_shell_word_force(word);
    }
    if let Some((prefix, val)) = word.split_once('=')
        && !prefix.is_empty()
        && is_safe_bare_token(prefix)
        && !val.is_empty()
        && !is_safe_bare_token(val)
    {
        return format!("{prefix}={}", quote_shell_word(val));
    }
    quote_shell_word(word)
}

fn contains_subslice(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains_subslice_str(haystack: &[String], needle: &[&str]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w.iter().map(String::as_str).eq(needle.iter().copied()))
}

impl LaunchOptions {
    /// Parse a Steam Launch Options string into `(env, wrapper, args)`.
    ///
    /// Preserves single/double quotes, embedded spaces, POSIX backslash escapes,
    /// empty quoted arguments, environment assignments, and arbitrary custom
    /// wrappers (Steam-parity policy: no 7-word allowlist or token-count cap).
    pub fn parse(raw: &str) -> Result<Self, LaunchOptionsError> {
        let tokens = tokenize_launch_options(raw)?;
        let Some(cmd_pos) = tokens
            .iter()
            .position(|tok| tok.value.eq_ignore_ascii_case("%command%"))
        else {
            return Ok(Self {
                env: Vec::new(),
                wrapper: Vec::new(),
                args: tokens.into_iter().map(|t| t.value).collect(),
            });
        };

        let mut env = Vec::new();
        let mut wrapper = Vec::new();
        let mut in_wrapper = false;
        for tok in tokens.iter().take(cmd_pos) {
            if !in_wrapper
                && let Some(eq) = tok.unquoted_eq
                && is_valid_env_name(&tok.value[..eq])
            {
                env.push((tok.value[..eq].to_owned(), tok.value[eq + 1..].to_owned()));
                continue;
            }
            in_wrapper = true;
            wrapper.push(tok.value.clone());
        }

        // Extra standalone %command% tokens after the first placeholder are dropped
        // (matching Steam and client::launch::UserOptions::parse), while literal
        // embedded substrings such as `--hint="%command%"` are preserved intact.
        let args = tokens[cmd_pos + 1..]
            .iter()
            .filter(|tok| !tok.value.eq_ignore_ascii_case("%command%"))
            .map(|tok| tok.value.clone())
            .collect();

        Ok(Self { env, wrapper, args })
    }

    /// True when no environment variables, wrappers, or game arguments are set.
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.wrapper.is_empty() && self.args.is_empty()
    }

    /// True when serialization emits a `%command%` prefix (`env` or `wrapper` non-empty).
    pub fn has_command_prefix(&self) -> bool {
        !self.env.is_empty() || !self.wrapper.is_empty()
    }

    /// True when any wrapper command invokes a Steam client binary (recursion guard),
    /// without restricting arbitrary non-7-word wrappers or `STEAM_*` env variables.
    pub fn invokes_steam_wrapper(&self) -> bool {
        self.wrapper.iter().any(|token| {
            if token
                .split_once('=')
                .is_some_and(|(key, _)| is_valid_env_name(key))
            {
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
        })
    }

    /// Look up the effective value of an environment variable (last wins if repeated).
    pub fn get_env(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Set or update an environment variable in place without disturbing other
    /// env vars, wrappers, or game arguments. Collapses any shadowed duplicate
    /// entries for `key` so [`LaunchOptions::get_env`] always observes `value`.
    pub fn set_env(
        &mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), LaunchOptionsError> {
        let key = key.into();
        let value = value.into();
        if !is_valid_env_name(&key) {
            return Err(LaunchOptionsError::InvalidEnvName(key));
        }
        if has_forbidden_control(&value) {
            return Err(LaunchOptionsError::NullOrControlChar);
        }
        let mut replaced = false;
        self.env.retain_mut(|(k, v)| {
            if k == &key {
                if !replaced {
                    *v = value.clone();
                    replaced = true;
                    true
                } else {
                    false
                }
            } else {
                true
            }
        });
        if !replaced {
            self.env.push((key, value));
        }
        Ok(())
    }

    /// Remove all leading environment entries for `key`, returning the last removed value.
    pub fn remove_env(&mut self, key: &str) -> Option<String> {
        let mut removed = None;
        self.env.retain(|(k, v)| {
            if k == key {
                removed = Some(v.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    /// Idempotently prepend a wrapper command token sequence (1 word or arbitrary
    /// multi-word non-7-word wrapper) before `%command%`.
    ///
    /// Returns `Ok(true)` if inserted, or `Ok(false)` if the exact sequence is
    /// already present in `self.wrapper`.
    pub fn inject_wrapper<I, S>(&mut self, tokens: I) -> Result<bool, LaunchOptionsError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let seq: Vec<String> = tokens.into_iter().map(Into::into).collect();
        if seq.is_empty() {
            return Ok(false);
        }
        for tok in &seq {
            if tok.is_empty() || tok.eq_ignore_ascii_case("%command%") {
                return Err(LaunchOptionsError::InvalidWrapperToken);
            }
            if has_forbidden_control(tok) {
                return Err(LaunchOptionsError::NullOrControlChar);
            }
        }
        if contains_subslice(&self.wrapper, &seq).is_some() {
            return Ok(false);
        }
        let mut next = Vec::with_capacity(seq.len() + self.wrapper.len());
        next.extend(seq);
        next.append(&mut self.wrapper);
        self.wrapper = next;
        Ok(true)
    }

    /// Remove the first exact contiguous occurrence of `tokens` from `self.wrapper`
    /// without altering other wrapper layers, env vars, or game arguments.
    pub fn strip_wrapper(&mut self, tokens: &[&str]) -> bool {
        let Some(pos) = contains_subslice_str(&self.wrapper, tokens) else {
            return false;
        };
        self.wrapper.drain(pos..pos + tokens.len());
        true
    }

    /// Compose an outer `%command%` wrapper layer template around `self`
    /// (e.g. `MANGOHUD=1 gamescope -W 1920 -H 1080 -- %command% --extra="a b"`).
    ///
    /// - Outer layer env vars are prepended as defaults without overwriting
    ///   existing explicit inner/user overrides for the same key.
    /// - Outer layer wrapper tokens are prepended idempotently before existing wrappers.
    /// - Outer layer trailing args are appended idempotently after existing game args.
    pub fn inject_wrapper_layer(&mut self, layer_template: &str) -> Result<bool, LaunchOptionsError> {
        if layer_template.trim().is_empty() {
            return Ok(false);
        }
        let raw_tokens = tokenize_launch_options(layer_template)?;
        if !raw_tokens
            .iter()
            .any(|tok| tok.value.eq_ignore_ascii_case("%command%"))
        {
            return Err(LaunchOptionsError::MissingCommandPlaceholder);
        }
        let layer = Self::parse(layer_template)?;
        let mut changed = false;

        let mut new_env: Vec<(String, String)> = Vec::with_capacity(layer.env.len() + self.env.len());
        for (k, v) in layer.env {
            if !self.env.iter().any(|(ek, _)| ek == &k) {
                if let Some((_, existing)) = new_env.iter_mut().find(|(ek, _)| ek == &k) {
                    *existing = v;
                } else {
                    new_env.push((k, v));
                }
                changed = true;
            }
        }
        if !new_env.is_empty() {
            new_env.append(&mut self.env);
            self.env = new_env;
        }

        if !layer.wrapper.is_empty() && self.inject_wrapper(layer.wrapper)? {
            changed = true;
        }

        if !layer.args.is_empty() && contains_subslice(&self.args, &layer.args).is_none() {
            self.args.extend(layer.args);
            changed = true;
        }

        Ok(changed)
    }

    /// Strip a previously injected `%command%` wrapper layer template from `self`.
    ///
    /// Removes matching contiguous wrapper tokens, removes env vars only when
    /// both key AND value match the layer (preserving explicit user overrides),
    /// and removes matching contiguous layer args.
    pub fn strip_wrapper_layer(&mut self, layer_template: &str) -> Result<bool, LaunchOptionsError> {
        if layer_template.trim().is_empty() {
            return Ok(false);
        }
        let raw_tokens = tokenize_launch_options(layer_template)?;
        if !raw_tokens
            .iter()
            .any(|tok| tok.value.eq_ignore_ascii_case("%command%"))
        {
            return Err(LaunchOptionsError::MissingCommandPlaceholder);
        }
        let layer = Self::parse(layer_template)?;
        let mut changed = false;

        if !layer.wrapper.is_empty()
            && let Some(pos) = contains_subslice(&self.wrapper, &layer.wrapper)
        {
            self.wrapper.drain(pos..pos + layer.wrapper.len());
            changed = true;
        }

        for (k, v) in &layer.env {
            let before = self.env.len();
            self.env.retain(|(ek, ev)| !(ek == k && ev == v));
            if self.env.len() != before {
                changed = true;
            }
        }

        if !layer.args.is_empty()
            && let Some(pos) = contains_subslice(&self.args, &layer.args)
        {
            self.args.drain(pos..pos + layer.args.len());
            changed = true;
        }

        Ok(changed)
    }

    /// Compose an ordered stack of launch option layers from outermost wrapper
    /// layer to innermost game/user options into a single normalized [`LaunchOptions`].
    pub fn compose_layers(outer_to_inner: &[&str]) -> Result<Self, LaunchOptionsError> {
        let Some((&innermost, outer_layers)) = outer_to_inner.split_last() else {
            return Ok(Self::default());
        };
        let mut composed = Self::parse(innermost)?;
        for &layer in outer_layers.iter().rev() {
            composed.inject_wrapper_layer(layer)?;
        }
        Ok(composed)
    }

    /// Render back into a shell-quoted Steam Launch Options string that
    /// round-trips losslessly through [`LaunchOptions::parse`].
    pub fn serialize(&self) -> String {
        let mut parts = Vec::with_capacity(self.env.len() + self.wrapper.len() + self.args.len() + 1);
        for (key, value) in &self.env {
            if value.is_empty() {
                parts.push(format!("{key}="));
            } else {
                parts.push(format!("{key}={}", quote_shell_word(value)));
            }
        }
        for (idx, word) in self.wrapper.iter().enumerate() {
            parts.push(format_word(word, idx == 0));
        }
        if self.has_command_prefix() {
            parts.push("%command%".to_owned());
        }
        for arg in &self.args {
            parts.push(format_word(arg, false));
        }
        parts.join(" ")
    }
}

impl std::fmt::Display for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.serialize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_tool_labels_do_not_override_explicit_registration() {
        assert_eq!(display_label("  ", "proton_11-arm64", true), "proton_11-arm64");
        assert_eq!(display_label("GE aarch64", "tool", true), "GE aarch64");
        assert_eq!(display_label("  Proton 11.0 ", "tool", true), "Proton 11.0 (ARM64)");
        assert_eq!(display_label("", "GE-Proton10-34", false), "GE-Proton10-34");
        let tool = CompatTool {
            app_id: Some(PROTON_11_ARM64), name: "proton_11-arm64".into(),
            display: "Localized display only".into(), dir: PathBuf::new(), runtime_app: Some(STEAMRT4_ARM64),
        };
        let tools = [tool];
        assert!(find_tool(&tools, "Localized display only").is_none());
        assert!(find_tool(&tools, "proton_11").is_none());
        assert_eq!(find_tool(&tools, "proton11_arm64").unwrap().app_id, Some(PROTON_11_ARM64));
        assert!(!forced_tool(Path::new(""), 0));
    }

    #[test]
    fn valve_names() {
        assert_eq!(valve_internal_name("Proton 11.0").as_deref(), Some("proton_11"));
        assert_eq!(valve_internal_name("Proton 9.0 (Beta)").as_deref(), Some("proton_9"));
        assert_eq!(valve_internal_name("Proton - Experimental").as_deref(), Some("proton_experimental"));
        assert_eq!(valve_internal_name("Proton Hotfix").as_deref(), Some("proton_hotfix"));
        assert_eq!(valve_internal_name("Proton 3.16").as_deref(), Some("proton_316"));
        assert_eq!(valve_internal_name("Proton EasyAntiCheat Runtime"), None);
        assert_eq!(valve_internal_name("Steam Linux Runtime 3.0 (sniper)"), None);
    }

    #[test]
    fn proton_architecture_and_explicit_mappings() {
        let root = std::env::temp_dir().join(format!("aurora-proton-arch-{}-{:?}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()));
        let apps = root.join("steamapps");
        // Identical display names, as seen when the architecture suffix is
        // absent. Both ARM and x86 versions must remain separately selectable.
        for (id, name, runtime) in [
            (1493710, "Proton Experimental", 4183110),
            (4427310, "Proton Experimental", 4185400),
            (4628710, "Proton 11.0", 4183110),
            (4628740, "Proton 11.0", 4185400),
            (1234567, "Proton 12.0", 4185400),
        ] {
            let dir = apps.join("common").join(id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("proton"), b"").unwrap();
            std::fs::write(dir.join("toolmanifest.vdf"), format!(r#""manifest" {{ "require_tool_appid" "{runtime}" }}"#)).unwrap();
            std::fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{id}" }}"#),
            ).unwrap();
        }
        let custom = root.join("compatibilitytools.d").join("cachyos");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("proton"), b"").unwrap();
        std::fs::write(custom.join("toolmanifest.vdf"), r#""manifest" { "require_tool_appid" "4185400" }"#).unwrap();
        std::fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "proton-cachyos-11.0-arm64" { "install_path" "." } } }"#,
        ).unwrap();

        let mut tools = compat_tools_in(&root, [root.join("compatibilitytools.d")]);
        assert_eq!(tools.len(), 6);
        for _ in 0..2 {
            assert_eq!(select_tool(tools.clone(), None, true).unwrap().app_id, Some(4427310));
            assert_eq!(select_tool(tools.clone(), None, false).unwrap().app_id, Some(1493710));
            for (key, id, runtime) in [
                ("proton_11", 4628710, 4183110),
                ("proton_11-arm64", 4628740, 4185400),
                ("proton11_arm64", 4628740, 4185400),
                ("proton_experimental", 1493710, 4183110),
                ("proton-experimental-arm64", 4427310, 4185400),
                ("4427310", 4427310, 4185400),
                ("proton_12-arm64", 1234567, 4185400),
            ] {
                let picked = select_tool(tools.clone(), Some(key), runtime != 4185400).unwrap();
                assert_eq!((picked.app_id, picked.runtime_app), (Some(id), Some(runtime)), "{key}");
            }
            let picked = select_tool(tools.clone(), Some("proton-cachyos-11.0-arm64"), false).unwrap();
            assert_eq!((picked.app_id, picked.dir), (None, custom.clone()));
            tools.reverse();
        }
        tools.retain(|t| !matches!(t.app_id, Some(4427310 | 1234567)));
        assert_eq!(select_tool(tools, None, true).unwrap().app_id, Some(4628740));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_unsafe_installdir_and_install_path() {
        let root = std::env::temp_dir().join(format!("sir-compat-unsafe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps = root.join("steamapps");
        let common = apps.join("common");
        std::fs::create_dir_all(&common).unwrap();
        // Plant `proton` in `steamapps/` so `common/..` would match `dir.join("proton").is_file()`!
        std::fs::write(apps.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            apps.join("appmanifest_1493710.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1493710\"\n\t\"name\"\t\"Proton - Experimental\"\n\t\"installdir\"\t\"..\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("appmanifest_1628350.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1628350\"\n\t\"name\"\t\"SteamLinuxRuntime_sniper\"\n\t\"installdir\"\t\"..\"\n}\n",
        )
        .unwrap();

        let custom = root.join("compatibilitytools.d");
        let escape_tool = custom.join("escape");
        std::fs::create_dir_all(&escape_tool).unwrap();
        std::fs::write(custom.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            escape_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"EscapeProton\"\n\t\t{\n\t\t\t\"install_path\"\t\"..\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let empty_tool = custom.join("empty-path");
        std::fs::create_dir_all(&empty_tool).unwrap();
        std::fs::write(empty_tool.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            empty_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"EmptyPathProton\"\n\t\t{\n\t\t\t\"install_path\"\t\"\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let valid_tool = custom.join("ge-proton");
        std::fs::create_dir_all(&valid_tool).unwrap();
        std::fs::write(valid_tool.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            valid_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"GE-Proton-Test\"\n\t\t{\n\t\t\t\"install_path\"\t\".\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let tools: Vec<_> = compat_tools(&root)
            .into_iter()
            .filter(|t| matches!(t.name.as_str(), "proton_experimental" | "EscapeProton" | "EmptyPathProton" | "GE-Proton-Test"))
            .collect();
        assert_eq!(tools.len(), 1, "accepted unsafe compat tools: {tools:?}");
        assert_eq!(tools[0].name, "GE-Proton-Test");
        assert!(app_dir(&root, 1628350).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefix_dir_prefers_pfx_and_falls_back_to_compatdata() {
        let root = std::env::temp_dir().join(format!("sir-compat-prefix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install_dir = root.join("steamapps").join("common").join("SomeGame");
        std::fs::create_dir_all(&install_dir).unwrap();

        assert_eq!(prefix_dir(&install_dir, 420), None);

        let compat = root.join("steamapps").join("compatdata").join("420");
        std::fs::create_dir_all(&compat).unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(compat.clone()));

        // A non-directory `pfx` file must fall back to `compatdata/<app>`.
        let pfx = compat.join("pfx");
        std::fs::write(&pfx, b"").unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(compat.clone()));
        std::fs::remove_file(&pfx).unwrap();

        std::fs::create_dir_all(&pfx).unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(pfx));

        // Unsafe traversal components in `install_dir` are rejected.
        assert_eq!(prefix_dir(&root.join("steamapps").join("common").join(".."), 420), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn armada_compat_mapping_read_only_reuse_with_bom_and_aliases() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-armada-compat-{}-{nonce}", std::process::id()));
        let apps = root.join("steamapps");
        for (id, name, runtime) in [
            (PROTON_11, "Proton 11.0", 4183110),
            (PROTON_11_ARM64, "Proton 11.0", STEAMRT4_ARM64),
            (PROTON_EXPERIMENTAL_ARM64, "Proton Experimental", STEAMRT4_ARM64),
        ] {
            let dir = apps.join("common").join(id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("proton"), b"").unwrap();
            std::fs::write(
                dir.join("toolmanifest.vdf"),
                format!(r#""manifest" {{ "require_tool_appid" "{runtime}" }}"#),
            )
            .unwrap();
            std::fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{id}" }}"#),
            )
            .unwrap();
        }
        let custom = root.join("compatibilitytools.d").join("custom-arm64");
        std::fs::create_dir_all(custom.join("files/lib/wine/aarch64-unix")).unwrap();
        std::fs::write(custom.join("proton"), b"").unwrap();
        std::fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "Custom-Proton-Test" { "install_path" "." } } }"#,
        )
        .unwrap();

        let cfg_dir = root.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice(
            br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"UnrelatedBinary"	"bad-"#,
        );
        raw.extend_from_slice(&[0xFF, 0xFE]);
        raw.extend_from_slice(
            br#"-bytes"
				"CompatToolMapping"
				{
					"0"
					{
						"name"		"proton_experimental_arm64"
						"config"	""
						"priority"	"75"
					}
					"553420"
					{
						"name"		" proton_11_arm64 "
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
        std::fs::write(&cfg_path, &raw).unwrap();

        assert_eq!(mapped_tool(&root, 553420), Some(("proton_11_arm64".into(), true)));
        assert_eq!(mapped_tool(&root, 999999), Some(("proton_experimental_arm64".into(), false)));
        assert!(forced_tool(&root, 553420));
        assert!(!forced_tool(&root, 999999));

        let tools = compat_tools_in(&root, [root.join("compatibilitytools.d")]);
        let tunic = select_tool(
            tools.clone(),
            mapped_tool(&root, 553420).as_ref().map(|(n, _)| n.as_str()),
            true,
        )
        .unwrap();
        assert_eq!(tunic.app_id, Some(PROTON_11_ARM64));
        assert!(tunic.is_arm64());

        let fallback = select_tool(
            tools.clone(),
            mapped_tool(&root, 999999).as_ref().map(|(n, _)| n.as_str()),
            true,
        )
        .unwrap();
        assert_eq!(fallback.app_id, Some(PROTON_EXPERIMENTAL_ARM64));
        assert!(fallback.is_arm64());

        assert_eq!(find_tool(&tools, "proton-11-arm64").unwrap().app_id, Some(PROTON_11_ARM64));
        assert_eq!(
            find_tool(&tools, "proton_experimental-arm64").unwrap().app_id,
            Some(PROTON_EXPERIMENTAL_ARM64)
        );
        // x86 registration stays separate from ARM64.
        let x86 = find_tool(&tools, "proton_11").unwrap();
        assert_eq!(x86.app_id, Some(PROTON_11));
        assert!(!x86.is_arm64());
        // ARM64 detection recognizes `files/lib/wine/aarch64-unix` even without an arm64 suffix.
        assert!(find_tool(&tools, "Custom-Proton-Test").unwrap().is_arm64());
        // Strict read-only reuse: config.vdf bytes must remain untouched.
        assert_eq!(std::fs::read(&cfg_path).unwrap(), raw);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_wine_cellar_versions_with_and_without_vdf() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-wine-cellar-{}-{nonce}", std::process::id()));
        let cellar = root.join("wine-cellar");
        let with_vdf = cellar.join("WC-Proton-9");
        let bare_arm = cellar.join("WineCellar-Proton-10-arm64");
        std::fs::create_dir_all(&with_vdf).unwrap();
        std::fs::create_dir_all(&bare_arm).unwrap();
        std::fs::write(with_vdf.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            with_vdf.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "WC-Proton-9" { "install_path" "." "display_name" "Wine Cellar Proton 9" } } }"#,
        )
        .unwrap();
        std::fs::write(bare_arm.join("proton"), b"#!/bin/sh\n").unwrap();

        let tools = compat_tools_in(&root, [cellar]);
        assert_eq!(tools.len(), 2);
        let first = tools.iter().find(|t| t.name == "WC-Proton-9").expect("vdf Wine Cellar tool");
        assert_eq!(first.display, "Wine Cellar Proton 9");
        assert!(first.is_wine_cellar());
        assert!(!first.is_arm64());
        let second = tools.iter().find(|t| t.name == "WineCellar-Proton-10-arm64").expect("standalone Wine Cellar tool");
        assert!(second.is_wine_cellar());
        assert!(second.is_arm64());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefix_user_dir_resolves_deterministically_pre_launch() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-prefix-prelaunch-{}-{nonce}", std::process::id()));
        let install_dir = root.join("steamapps").join("common").join("TUNIC");
        std::fs::create_dir_all(&install_dir).unwrap();
        let expected = root.join("steamapps").join("compatdata").join("553420").join("pfx").join("drive_c").join("users").join("steamuser");
        // Prefix does not exist yet, but steamapps does -> deterministic path returned.
        assert_eq!(prefix_user_dir(&install_dir, 553420), Some(expected));
        // Non-existent library root returns None.
        let missing = root.join("missing-lib").join("steamapps").join("common").join("TUNIC");
        assert_eq!(prefix_user_dir(&missing, 553420), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_truncated_and_nul_vdf_files_fail_resiliently_without_mutating() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-malformed-{}-{nonce}", std::process::id()));
        let cfg_dir = root.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");

        for broken in [
            b"".as_slice(),
            &[0xFF, 0xFE],
            &[0xFF, 0xFE, 0x22],
            b"\"InstallConfigStore\" { \"Software\" { \"Valve\" {",
            b"\"InstallConfigStore\" { \"k\" \"a\0b\" }",
        ] {
            std::fs::write(&cfg_path, broken).unwrap();
            assert_eq!(mapped_tool(&root, 553420), None);
            assert!(!forced_tool(&root, 553420));
            assert_eq!(std::fs::read(&cfg_path).unwrap(), broken);
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn p03b_p04b_command_launch_options_complex_quoting_env_escapes_and_roundtrip() {
        // Canonical brief scenario: mixed double/single quotes, embedded spaces,
        // wrapper, %command%, and quoted flag values + bare flags.
        let raw = r#"FOO="hello world" BAR='a b' gamemoderun %command% --opt="x y" --flag"#;
        let parsed = LaunchOptions::parse(raw).unwrap();
        assert_eq!(
            parsed.env,
            vec![
                ("FOO".into(), "hello world".into()),
                ("BAR".into(), "a b".into()),
            ]
        );
        assert_eq!(parsed.wrapper, vec!["gamemoderun"]);
        assert_eq!(parsed.args, vec!["--opt=x y", "--flag"]);

        let serialized = parsed.serialize();
        assert_eq!(
            LaunchOptions::parse(&serialized).unwrap(),
            parsed,
            "round-trip failed for serialized: {serialized}"
        );

        // Escaped quotes, backslashes, Windows paths, single-quote literals,
        // unquoted escapes, adjacent quotes, empty values/args, and Unicode.
        let escaped_raw = concat!(
            r#"ESCAPED="say \"hi\" \\ \$5 \`ok\`" "#,
            r#"WIN_PATH="C:\Games\My Game" "#,
            r#"WIN_DIR="C:\Games\\" "#,
            r#"SINGLE='keep \n "quotes" $RAW' "#,
            r#"UNQUOTED=hello\ world "#,
            r#"MIXED='can'\''t '"stop \"now\"" "#,
            r#"EMPTY= EMPTY_Q="" "#,
            r#"LANG="zh_CN.UTF-8" "#,
            r#"/opt/My\ Wrappers/run.sh "/opt/dir with spaces/tool" "#,
            r#"%COMMAND% "#,
            r#"--save '存档 1' --empty "" --empty2 '' --msg='it'\''s "ok" \ $1 `x`'"#,
        );
        let complex = LaunchOptions::parse(escaped_raw).unwrap();
        assert_eq!(complex.get_env("ESCAPED"), Some(r#"say "hi" \ $5 `ok`"#));
        assert_eq!(complex.get_env("WIN_PATH"), Some(r#"C:\Games\My Game"#));
        assert_eq!(complex.get_env("WIN_DIR"), Some(r#"C:\Games\"#));
        assert_eq!(complex.get_env("SINGLE"), Some(r#"keep \n "quotes" $RAW"#));
        assert_eq!(complex.get_env("UNQUOTED"), Some("hello world"));
        assert_eq!(complex.get_env("MIXED"), Some(r#"can't stop "now""#));
        assert_eq!(complex.get_env("EMPTY"), Some(""));
        assert_eq!(complex.get_env("EMPTY_Q"), Some(""));
        assert_eq!(complex.get_env("LANG"), Some("zh_CN.UTF-8"));
        assert_eq!(
            complex.wrapper,
            vec!["/opt/My Wrappers/run.sh", "/opt/dir with spaces/tool"]
        );
        assert_eq!(
            complex.args,
            vec![
                "--save",
                "存档 1",
                "--empty",
                "",
                "--empty2",
                "",
                r#"--msg=it's "ok" \ $1 `x`"#,
            ]
        );
        let rt = complex.serialize();
        assert_eq!(
            LaunchOptions::parse(&rt).unwrap(),
            complex,
            "complex escaped round-trip failed for: {rt}"
        );

        // Quoted wrapper token resembling NAME=VAL stays in wrapper (not promoted to env).
        let literal_eq_wrapper = LaunchOptions::parse(r#""FOO=not an env" %command% --ok"#).unwrap();
        assert!(literal_eq_wrapper.env.is_empty());
        assert_eq!(literal_eq_wrapper.wrapper, vec!["FOO=not an env"]);
        assert_eq!(
            LaunchOptions::parse(&literal_eq_wrapper.serialize()).unwrap(),
            literal_eq_wrapper
        );

        // Quoted/uppercase %command% markers split cleanly while embedded literals stay args.
        for marker in ["%command%", "%COMMAND%", "\"%command%\"", "'%Command%'"] {
            let s = format!(r#"FOO="a b" gamemoderun {marker} --hint="%command%" 'a %command% b' %command%2"#);
            let p = LaunchOptions::parse(&s).unwrap();
            assert_eq!(p.env, vec![("FOO".into(), "a b".into())]);
            assert_eq!(p.wrapper, vec!["gamemoderun"]);
            assert_eq!(p.args, vec!["--hint=%command%", "a %command% b", "%command%2"]);
            assert_eq!(LaunchOptions::parse(&p.serialize()).unwrap(), p);
        }
    }

    #[test]
    fn p03b_p04b_command_wrapper_inject_strip_multi_layer_and_non_7_word_steam_parity() {
        let base_raw = r#"FOO="hello world" BAR='a b' gamemoderun %command% --opt="x y" --flag"#;
        let base = LaunchOptions::parse(base_raw).unwrap();

        // Steam-parity non-7-word wrappers (arbitrary custom binaries and >7 wrapper tokens).
        let non_7_word_layer = concat!(
            r#"DXVK_HUD="fps,frametimes" "#,
            r#"gamescope -W 1920 -H 1080 -r 60 --adaptive-sync --hdr-enabled -- "#,
            r#""/opt/custom tools/my wrapper.sh" --profile "Odin 3" --threads 8 %command% --extra="z w""#,
        );
        let armada_layer = r#"ENABLE_GAMESCOPE_WSI=1 /usr/libexec/armada/armada-game-launch %command%"#;

        // Multi-layer composition (outermost -> middle -> innermost).
        let composed = LaunchOptions::compose_layers(&[non_7_word_layer, armada_layer, base_raw]).unwrap();
        assert!(!composed.invokes_steam_wrapper());
        assert!(
            composed.wrapper.len() > 7,
            "must preserve arbitrary >7-word non-allowlist wrappers: {:?}",
            composed.wrapper
        );
        assert_eq!(composed.get_env("FOO"), Some("hello world"));
        assert_eq!(composed.get_env("BAR"), Some("a b"));
        assert_eq!(composed.get_env("DXVK_HUD"), Some("fps,frametimes"));
        assert_eq!(composed.get_env("ENABLE_GAMESCOPE_WSI"), Some("1"));
        assert_eq!(composed.args, vec!["--opt=x y", "--flag", "--extra=z w"]);

        // Serializing and re-parsing the multi-layer stack is 100% lossless.
        let serialized = composed.serialize();
        let mut reparsed = LaunchOptions::parse(&serialized).unwrap();
        assert_eq!(reparsed, composed);

        // Re-injecting the same wrapper or layer is strictly idempotent (zero duplication).
        assert!(!reparsed.inject_wrapper(["/usr/libexec/armada/armada-game-launch"]).unwrap());
        assert!(!reparsed.inject_wrapper_layer(non_7_word_layer).unwrap());
        assert_eq!(reparsed, composed);

        // Strip injected layers back out -> restores original base options losslessly!
        assert!(reparsed.strip_wrapper_layer(non_7_word_layer).unwrap());
        let mid_serialized = reparsed.serialize();
        let mut mid_reparsed = LaunchOptions::parse(&mid_serialized).unwrap();
        assert_eq!(mid_reparsed, reparsed);
        assert!(mid_reparsed.strip_wrapper_layer(armada_layer).unwrap());
        assert_eq!(mid_reparsed, base);
        assert_eq!(LaunchOptions::parse(&mid_reparsed.serialize()).unwrap(), base);

        // Direct inject_wrapper / strip_wrapper + set_env / remove_env preserve unrelated entries.
        let mut custom = base.clone();
        assert!(custom.inject_wrapper(["box64", "--dynarec", "1"]).unwrap());
        custom.set_env("BOX64_LOG", "1").unwrap();
        let rt_custom = LaunchOptions::parse(&custom.serialize()).unwrap();
        assert_eq!(rt_custom, custom);
        assert!(custom.strip_wrapper(&["box64", "--dynarec", "1"]));
        assert_eq!(custom.remove_env("BOX64_LOG").as_deref(), Some("1"));
        assert_eq!(custom, base);

        // Outer layer default env must NOT overwrite explicit user env override,
        // and stripping the outer layer must NOT delete the user's explicit override.
        let mut user_override = LaunchOptions::parse("MANGOHUD=0 %command% --novid").unwrap();
        let hud_layer = "MANGOHUD=1 mangohud --dlsym %command%";
        assert!(user_override.inject_wrapper_layer(hud_layer).unwrap());
        assert_eq!(user_override.get_env("MANGOHUD"), Some("0"));
        assert_eq!(user_override.wrapper, vec!["mangohud", "--dlsym"]);
        assert!(user_override.strip_wrapper_layer(hud_layer).unwrap());
        assert_eq!(user_override.get_env("MANGOHUD"), Some("0"));
        assert!(user_override.wrapper.is_empty());
        assert_eq!(user_override.args, vec!["--novid"]);

        // Duplicate standalone %command% in raw input collapses cleanly without mangling args.
        let dup_cmd = LaunchOptions::parse(r#"FOO="a b" gamemoderun %command% --one %COMMAND% --two="c d""#).unwrap();
        assert_eq!(dup_cmd.env, vec![("FOO".into(), "a b".into())]);
        assert_eq!(dup_cmd.wrapper, vec!["gamemoderun"]);
        assert_eq!(dup_cmd.args, vec!["--one", "--two=c d"]);
        assert_eq!(LaunchOptions::parse(&dup_cmd.serialize()).unwrap(), dup_cmd);

        // Repeated env keys in raw input: set_env updates cleanly without leaving shadowed duplicates,
        // and `env KEY=VAL` prefix commands + mixed quote/backslash wrapper paths round-trip losslessly.
        let mut dup_env = LaunchOptions::parse("FOO=1 BAR=ok FOO=2 %command% --flag").unwrap();
        assert_eq!(dup_env.get_env("FOO"), Some("2"));
        dup_env.set_env("FOO", "hello world").unwrap();
        assert_eq!(dup_env.get_env("FOO"), Some("hello world"));
        assert_eq!(dup_env.env, vec![("FOO".into(), "hello world".into()), ("BAR".into(), "ok".into())]);

        let env_cmd = LaunchOptions::parse(
            r#"WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" FOO="hello world" BAR='a b' env MANGOHUD=1 "/opt/Odin's \"3\" \\Wrap/run.sh" %command% --opt="x y" --flag"#,
        )
        .unwrap();
        assert_eq!(env_cmd.get_env("WINEDLLOVERRIDES"), Some("dinput8=n,b;dbghelp=n,b"));
        assert_eq!(env_cmd.get_env("FOO"), Some("hello world"));
        assert_eq!(env_cmd.get_env("BAR"), Some("a b"));
        assert_eq!(
            env_cmd.wrapper,
            vec!["env", "MANGOHUD=1", r#"/opt/Odin's "3" \Wrap/run.sh"#]
        );
        assert_eq!(env_cmd.args, vec!["--opt=x y", "--flag"]);
        assert_eq!(LaunchOptions::parse(&env_cmd.serialize()).unwrap(), env_cmd);
    }

    #[test]
    fn p03b_p04b_command_launch_options_empty_whitespace_args_only_and_error_boundaries() {
        // Empty and whitespace-only options round-trip cleanly to empty.
        for empty in ["", "   ", "\t  \t"] {
            let mut opts = LaunchOptions::parse(empty).unwrap();
            assert!(opts.is_empty());
            assert!(!opts.has_command_prefix());
            assert_eq!(opts.serialize(), "");
            assert!(opts.inject_wrapper(["gamemoderun"]).unwrap());
            assert_eq!(opts.serialize(), "gamemoderun %command%");
            assert_eq!(LaunchOptions::parse(&opts.serialize()).unwrap(), opts);
            assert!(opts.strip_wrapper(&["gamemoderun"]));
            assert!(opts.is_empty());
            assert_eq!(opts.serialize(), "");
        }

        // Args-only (no %command%) -> inject wrapper -> strip wrapper restores args-only cleanly.
        let mut args_only = LaunchOptions::parse(r#"--opt="x y" --flag"#).unwrap();
        assert!(!args_only.has_command_prefix());
        assert_eq!(args_only.args, vec!["--opt=x y", "--flag"]);
        assert!(args_only.inject_wrapper(["/opt/custom/my wrapper", "--fast"]).unwrap());
        let with_wrapper = args_only.serialize();
        assert_eq!(with_wrapper, r#""/opt/custom/my wrapper" --fast %command% --opt="x y" --flag"#);
        let mut reparsed = LaunchOptions::parse(&with_wrapper).unwrap();
        assert_eq!(reparsed, args_only);
        assert!(reparsed.strip_wrapper(&["/opt/custom/my wrapper", "--fast"]));
        assert!(!reparsed.has_command_prefix());
        assert_eq!(reparsed.serialize(), r#"--opt="x y" --flag"#);

        // Steam recursion detector catches Steam wrapper binaries, ignores STEAM_* env vars.
        assert!(LaunchOptions::parse("steam %command%").unwrap().invokes_steam_wrapper());
        assert!(LaunchOptions::parse("/usr/bin/steam.sh %command%").unwrap().invokes_steam_wrapper());
        assert!(LaunchOptions::parse("mangohud /usr/bin/steamwebhelper %command%").unwrap().invokes_steam_wrapper());
        assert!(!LaunchOptions::parse("STEAM_DIR=/home/deck/.local/share/Steam gamemoderun %command%").unwrap().invokes_steam_wrapper());

        // Malformed inputs fail closed with typed errors.
        assert_eq!(
            LaunchOptions::parse(r#"FOO="unclosed %command%"#),
            Err(LaunchOptionsError::UnclosedQuote('"'))
        );
        assert_eq!(
            LaunchOptions::parse("BAR='unclosed %command%"),
            Err(LaunchOptionsError::UnclosedQuote('\''))
        );
        assert_eq!(
            LaunchOptions::parse(r#"gamemoderun %command% --bad\"#),
            Err(LaunchOptionsError::TrailingEscape)
        );
        assert_eq!(
            LaunchOptions::parse("FOO=1\0%command%"),
            Err(LaunchOptionsError::NullOrControlChar)
        );
        assert_eq!(
            LaunchOptions::parse("FOO=1\n%command%"),
            Err(LaunchOptionsError::NullOrControlChar)
        );
        assert_eq!(
            LaunchOptions::default().set_env("1BAD", "x"),
            Err(LaunchOptionsError::InvalidEnvName("1BAD".into()))
        );
        assert_eq!(
            LaunchOptions::default().inject_wrapper(["%command%"]),
            Err(LaunchOptionsError::InvalidWrapperToken)
        );
        assert_eq!(
            LaunchOptions::default().inject_wrapper_layer("gamemoderun --no-placeholder"),
            Err(LaunchOptionsError::MissingCommandPlaceholder)
        );
    }

    #[test]
    fn p04b_discovers_lepton_armada_and_non_proton_commandline_tools_alongside_proton() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-lepton-{}-{nonce}", std::process::id()));
        let compat_dir = root.join("compatibilitytools.d");

        // 1. lepton_armada declaring `commandline` directly inside compatibilitytool.vdf (NO `proton` file).
        let lepton_dir = compat_dir.join("lepton-armada");
        std::fs::create_dir_all(lepton_dir.join("bin")).unwrap();
        let lepton_bin = lepton_dir.join("bin").join("lepton-armada");
        std::fs::write(&lepton_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lepton_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools"
{
	"compat_tools"
	{
		"lepton_armada"
		{
			"install_path"	"."
			"display_name"	"Lepton (Armada)"
			"commandline"	"/bin/lepton-armada --android %verb%"
			"from_oslist"	"android"
			"to_oslist"	"linux"
		}
	}
}
"#,
        )
        .unwrap();

        // 2. Luxtorpeda-style tool declaring `commandline` in toolmanifest.vdf (NO `proton` file).
        let lux_dir = compat_dir.join("luxtorpeda");
        std::fs::create_dir_all(&lux_dir).unwrap();
        let lux_bin = lux_dir.join("luxtorpeda");
        std::fs::write(&lux_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lux_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "luxtorpeda" { "install_path" "." "display_name" "Luxtorpeda" "from_oslist" "windows" "to_oslist" "linux" } } }"#,
        )
        .unwrap();
        std::fs::write(
            lux_dir.join("toolmanifest.vdf"),
            r#""manifest" { "version" "2" "commandline" "/luxtorpeda %verb%" }"#,
        )
        .unwrap();

        // 3. Subdirectory `install_path` with quoted space-containing binary in `commandline`.
        let sub_dir = compat_dir.join("custom-sub").join("runner");
        std::fs::create_dir_all(sub_dir.join("my bin")).unwrap();
        let sub_bin = sub_dir.join("my bin").join("run.sh");
        std::fs::write(&sub_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            compat_dir.join("custom-sub").join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "custom_sub_tool" { "install_path" "runner" "display_name" "Custom Sub" "commandline" "\"/my bin/run.sh\" %verb%" } } }"#,
        )
        .unwrap();

        // 4. Classic GE-Proton with `proton` file (no `commandline`).
        let ge_dir = compat_dir.join("GE-Proton10-34");
        std::fs::create_dir_all(&ge_dir).unwrap();
        let ge_proton = ge_dir.join("proton");
        std::fs::write(&ge_proton, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            ge_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-34" { "install_path" "." "display_name" "GE-Proton 10-34" "from_oslist" "windows" "to_oslist" "linux" } } }"#,
        )
        .unwrap();

        let tools = compat_tools_in(&root, [compat_dir]);
        assert_eq!(tools.len(), 4, "discovered tools: {tools:?}");

        let lepton = find_tool(&tools, "lepton_armada").expect("lepton_armada must be discovered");
        assert_eq!(lepton.name, "lepton_armada");
        assert_eq!(lepton.display, "Lepton (Armada)");
        assert_eq!(lepton.dir, lepton_dir);
        assert_eq!(lepton.script(), lepton_bin);
        assert_eq!(
            lepton.commandline(),
            Some((lepton_bin.clone(), vec!["--android".into(), "%verb%".into()]))
        );

        let lux = find_tool(&tools, "luxtorpeda").expect("luxtorpeda must be discovered");
        assert_eq!(lux.script(), lux_bin);
        assert_eq!(lux.commandline(), Some((lux_bin.clone(), vec!["%verb%".into()])));

        let custom_sub = find_tool(&tools, "custom_sub_tool").expect("subdir commandline tool must be discovered");
        assert_eq!(custom_sub.dir, sub_dir);
        assert_eq!(custom_sub.script(), sub_bin);
        assert_eq!(custom_sub.commandline(), Some((sub_bin.clone(), vec!["%verb%".into()])));

        let ge = find_tool(&tools, "GE-Proton10-34").expect("GE-Proton must still be discovered");
        assert_eq!(ge.script(), ge_proton);
        assert_eq!(ge.commandline(), Some((ge_proton.clone(), Vec::new())));

        // Explicit mapping selects lepton_armada or luxtorpeda; automatic Windows fallback still picks Proton!
        assert_eq!(select_tool(tools.clone(), Some("lepton_armada"), true).unwrap().name, "lepton_armada");
        assert_eq!(select_tool(tools.clone(), Some("LEPTON_ARMADA"), false).unwrap().name, "lepton_armada");
        assert_eq!(select_tool(tools.clone(), Some("luxtorpeda"), true).unwrap().name, "luxtorpeda");
        assert_eq!(select_tool(tools, None, true).unwrap().name, "GE-Proton10-34");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn p04b_rejects_malformed_missing_traversal_and_unsafe_commandline_or_install_path() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-unsafe-vdf-{}-{nonce}", std::process::id()));
        let compat_dir = root.join("compatibilitytools.d");
        std::fs::create_dir_all(&compat_dir).unwrap();

        // Plant a real executable file OUTSIDE every tool folder to prove escapes cannot reach it.
        let outside_bin = root.join("outside-escape.sh");
        std::fs::write(&outside_bin, b"#!/bin/sh\n").unwrap();
        let outside_compat_bin = compat_dir.join("sibling-escape.sh");
        std::fs::write(&outside_compat_bin, b"#!/bin/sh\n").unwrap();

        // 1. Malformed / truncated compatibilitytool.vdf (even if a `proton` binary sits beside it).
        let bad_syntax = compat_dir.join("bad-syntax");
        std::fs::create_dir_all(&bad_syntax).unwrap();
        std::fs::write(bad_syntax.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(bad_syntax.join("compatibilitytool.vdf"), b"\"compatibilitytools\" { \"compat_tools\" {").unwrap();

        // 2. Empty commandline (must fail closed even when `proton` exists).
        let empty_cmd = compat_dir.join("empty-cmd");
        std::fs::create_dir_all(&empty_cmd).unwrap();
        std::fs::write(empty_cmd.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            empty_cmd.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "EmptyCmdTool" { "install_path" "." "commandline" "   " } } }"#,
        )
        .unwrap();

        // 3. Missing target binary in commandline.
        let missing_bin = compat_dir.join("missing-bin");
        std::fs::create_dir_all(&missing_bin).unwrap();
        std::fs::write(
            missing_bin.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "MissingBinTool" { "install_path" "." "commandline" "/lepton %verb%" } } }"#,
        )
        .unwrap();

        // 4. Placeholder-only commandline (`%verb%`) with no binary.
        let verb_only = compat_dir.join("verb-only");
        std::fs::create_dir_all(&verb_only).unwrap();
        std::fs::write(
            verb_only.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "VerbOnlyTool" { "install_path" "." "commandline" "%verb%" } } }"#,
        )
        .unwrap();

        // 5. Path traversal in commandline (`../sibling-escape.sh` and `/../sibling-escape.sh`).
        for (folder_name, tool_name, cmd) in [
            ("trav-rel", "TravRelTool", "../sibling-escape.sh %verb%"),
            ("trav-slash", "TravSlashTool", "/../sibling-escape.sh %verb%"),
            ("trav-nested", "TravNestedTool", "sub/../../sibling-escape.sh %verb%"),
            ("abs-etc", "AbsEtcTool", "/etc/passwd %verb%"),
            ("unc-escape", "UncEscapeTool", "//server/share/evil.sh %verb%"),
            ("win-drive", "WinDriveTool", "C:\\Windows\\System32\\cmd.exe %verb%"),
            ("unclosed-q", "UnclosedQuoteTool", "\"/lepton %verb%"),
        ] {
            let d = compat_dir.join(folder_name);
            std::fs::create_dir_all(d.join("sub")).unwrap();
            std::fs::write(
                d.join("compatibilitytool.vdf"),
                format!(
                    r#""compatibilitytools" {{ "compat_tools" {{ "{tool_name}" {{ "install_path" "." "commandline" "{}" }} }} }}"#,
                    cmd.replace('\\', "\\\\").replace('"', "\\\"")
                ),
            )
            .unwrap();
        }

        // 6. Absolute escape in commandline using an actual existing outside path.
        let abs_real = compat_dir.join("abs-real");
        std::fs::create_dir_all(&abs_real).unwrap();
        let outside_str = outside_bin.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            abs_real.join("compatibilitytool.vdf"),
            format!(
                r#""compatibilitytools" {{ "compat_tools" {{ "AbsRealTool" {{ "install_path" "." "commandline" "{outside_str} %verb%" }} }} }}"#
            ),
        )
        .unwrap();

        // 7. Absolute and traversal `install_path` escapes + NUL-corrupted compatibilitytool.vdf.
        let abs_install = compat_dir.join("abs-install");
        std::fs::create_dir_all(&abs_install).unwrap();
        std::fs::write(
            abs_install.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "AbsInstallTool" { "install_path" "/tmp" "commandline" "/sh %verb%" } } }"#,
        )
        .unwrap();

        let nul_vdf = compat_dir.join("nul-vdf");
        std::fs::create_dir_all(&nul_vdf).unwrap();
        std::fs::write(nul_vdf.join("lepton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            nul_vdf.join("compatibilitytool.vdf"),
            b"\"compatibilitytools\" { \"compat_tools\" { \"NulTool\" { \"install_path\" \".\" \"commandline\" \"/lepton\0 %verb%\" } } }",
        )
        .unwrap();

        // 8. Directory target in commandline (points to a dir, not a file).
        let dir_target = compat_dir.join("dir-target");
        std::fs::create_dir_all(dir_target.join("lepton")).unwrap();
        std::fs::write(
            dir_target.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "DirTargetTool" { "install_path" "." "commandline" "/lepton %verb%" } } }"#,
        )
        .unwrap();

        // 9. Bad toolmanifest.vdf traversal commandline.
        let bad_manifest = compat_dir.join("bad-manifest");
        std::fs::create_dir_all(&bad_manifest).unwrap();
        std::fs::write(bad_manifest.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            bad_manifest.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "BadManifestTool" { "install_path" "." } } }"#,
        )
        .unwrap();
        std::fs::write(
            bad_manifest.join("toolmanifest.vdf"),
            r#""manifest" { "version" "2" "commandline" "../sibling-escape.sh %verb%" }"#,
        )
        .unwrap();

        // 10. Bare compatibilitytool.vdf with neither commandline nor proton.
        let bare_vdf = compat_dir.join("bare-vdf");
        std::fs::create_dir_all(&bare_vdf).unwrap();
        std::fs::write(
            bare_vdf.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "BareNoExeTool" { "install_path" "." } } }"#,
        )
        .unwrap();

        // 11. Unix-only unsafe symlink escapes (escaping executable symlink + escaping VDF symlink).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_exe = compat_dir.join("sym-exe-escape");
            std::fs::create_dir_all(&sym_exe).unwrap();
            symlink(&outside_bin, sym_exe.join("lepton")).unwrap();
            std::fs::write(
                sym_exe.join("compatibilitytool.vdf"),
                r#""compatibilitytools" { "compat_tools" { "SymExeEscape" { "install_path" "." "commandline" "/lepton %verb%" } } }"#,
            )
            .unwrap();

            let sym_vdf = compat_dir.join("sym-vdf-escape");
            std::fs::create_dir_all(&sym_vdf).unwrap();
            std::fs::write(sym_vdf.join("lepton"), b"#!/bin/sh\n").unwrap();
            let outside_vdf = root.join("outside.vdf");
            std::fs::write(
                &outside_vdf,
                r#""compatibilitytools" { "compat_tools" { "SymVdfEscape" { "install_path" "." "commandline" "/lepton %verb%" } } }"#,
            )
            .unwrap();
            symlink(&outside_vdf, sym_vdf.join("compatibilitytool.vdf")).unwrap();
        }

        // Control: one legitimate lepton_armada sibling must still be discovered cleanly.
        let good = compat_dir.join("lepton-good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("lepton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            good.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "lepton_armada" { "install_path" "." "display_name" "Lepton (Armada)" "commandline" "/lepton %verb%" } } }"#,
        )
        .unwrap();

        let tools = compat_tools_in(&root, [compat_dir]);
        assert_eq!(tools.len(), 1, "unsafe compat tools must all be rejected; got: {tools:?}");
        assert_eq!(tools[0].name, "lepton_armada");
        assert_eq!(tools[0].script(), good.join("lepton"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn p04b_build_command_argv_expands_lepton_armada_toolmanifest_and_quoted_templates() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-argv-{}-{nonce}", std::process::id()));
        let compat_dir = root.join("compatibilitytools.d");

        // 1. lepton_armada declaring `--android %verb%` in compatibilitytool.vdf.
        let lepton_dir = compat_dir.join("lepton-armada");
        std::fs::create_dir_all(lepton_dir.join("bin")).unwrap();
        let lepton_bin = lepton_dir.join("bin").join("lepton-armada");
        std::fs::write(&lepton_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lepton_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools"
{
	"compat_tools"
	{
		"lepton_armada"
		{
			"install_path"	"."
			"display_name"	"Lepton (Armada)"
			"commandline"	"/bin/lepton-armada --android %verb%"
			"from_oslist"	"android"
			"to_oslist"	"linux"
		}
	}
}
"#,
        )
        .unwrap();

        // 2. toolmanifest.vdf declaring quoted flags, embedded %VERB%, and standalone %verb%.
        let quoted_dir = compat_dir.join("quoted-android");
        std::fs::create_dir_all(quoted_dir.join("my bin")).unwrap();
        let quoted_bin = quoted_dir.join("my bin").join("run-android.sh");
        std::fs::write(&quoted_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            quoted_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "quoted_android" { "install_path" "." "from_oslist" "android" } } }"#,
        )
        .unwrap();
        std::fs::write(
            quoted_dir.join("toolmanifest.vdf"),
            r#""manifest" { "version" "2" "commandline" "\"/my bin/run-android.sh\" --profile \"Odin 3\" --opt='a b' --mode=%VERB% %verb% --" }"#,
        )
        .unwrap();

        // 3. Explicit commandline WITHOUT `%verb%` must NOT inject `waitforexitandrun`.
        let direct_dir = compat_dir.join("direct-android");
        std::fs::create_dir_all(&direct_dir).unwrap();
        let direct_bin = direct_dir.join("lepton-direct");
        std::fs::write(&direct_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            direct_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "direct_android" { "install_path" "." "commandline" "/lepton-direct --android --gpu vulkan" } } }"#,
        )
        .unwrap();

        // 4. toolmanifest.vdf with classic `/proton %verb%`.
        let proton_manifest_dir = compat_dir.join("proton-manifest");
        std::fs::create_dir_all(&proton_manifest_dir).unwrap();
        let proton_manifest_bin = proton_manifest_dir.join("proton");
        std::fs::write(&proton_manifest_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            proton_manifest_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "Proton-Manifest" { "install_path" "." "from_oslist" "windows" } } }"#,
        )
        .unwrap();
        std::fs::write(
            proton_manifest_dir.join("toolmanifest.vdf"),
            r#""manifest" { "version" "2" "commandline" "/proton %verb%" }"#,
        )
        .unwrap();

        // 5. Classic Proton WITHOUT explicit commandline -> implicit verb fallback.
        let classic_dir = compat_dir.join("GE-Proton-Classic");
        std::fs::create_dir_all(&classic_dir).unwrap();
        let classic_bin = classic_dir.join("proton");
        std::fs::write(&classic_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            classic_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton-Classic" { "install_path" "." } } }"#,
        )
        .unwrap();

        let tools = compat_tools_in(&root, [compat_dir]);
        assert_eq!(tools.len(), 5, "discovered tools: {tools:?}");

        let target_apk = vec!["/games/demo.apk".to_owned(), "--fullscreen".to_owned()];
        let target_exe = vec!["/games/demo.exe".to_owned(), "-dx12".to_owned()];

        let lepton = find_tool(&tools, "lepton_armada").unwrap();
        assert_eq!(
            lepton.build_command_argv("waitforexitandrun", &target_apk),
            Some((
                lepton_bin.clone(),
                vec![
                    "--android".into(),
                    "waitforexitandrun".into(),
                    "/games/demo.apk".into(),
                    "--fullscreen".into(),
                ]
            ))
        );
        assert_eq!(
            lepton.build_command_argv("run", &[]),
            Some((lepton_bin.clone(), vec!["--android".into(), "run".into()]))
        );

        let quoted = find_tool(&tools, "quoted_android").unwrap();
        assert_eq!(
            quoted.build_command_argv("waitforexitandrun", &target_apk),
            Some((
                quoted_bin,
                vec![
                    "--profile".into(),
                    "Odin 3".into(),
                    "--opt=a b".into(),
                    "--mode=waitforexitandrun".into(),
                    "waitforexitandrun".into(),
                    "--".into(),
                    "/games/demo.apk".into(),
                    "--fullscreen".into(),
                ]
            ))
        );

        // Explicit template without `%verb%` omits `waitforexitandrun` and accepts empty verb.
        let direct = find_tool(&tools, "direct_android").unwrap();
        assert_eq!(
            direct.build_command_argv("waitforexitandrun", &target_apk),
            Some((
                direct_bin.clone(),
                vec![
                    "--android".into(),
                    "--gpu".into(),
                    "vulkan".into(),
                    "/games/demo.apk".into(),
                    "--fullscreen".into(),
                ]
            ))
        );
        assert_eq!(
            direct.build_command_argv("", &target_apk),
            Some((
                direct_bin,
                vec![
                    "--android".into(),
                    "--gpu".into(),
                    "vulkan".into(),
                    "/games/demo.apk".into(),
                    "--fullscreen".into(),
                ]
            ))
        );

        // toolmanifest.vdf `/proton %verb%` and classic Proton fallback both expand cleanly.
        let proton_m = find_tool(&tools, "Proton-Manifest").unwrap();
        assert_eq!(
            proton_m.build_command_argv("waitforexitandrun", &target_exe),
            Some((
                proton_manifest_bin,
                vec!["waitforexitandrun".into(), "/games/demo.exe".into(), "-dx12".into()]
            ))
        );
        let classic = find_tool(&tools, "GE-Proton-Classic").unwrap();
        assert_eq!(
            classic.build_command_argv("waitforexitandrun", &target_exe),
            Some((
                classic_bin,
                vec!["waitforexitandrun".into(), "/games/demo.exe".into(), "-dx12".into()]
            ))
        );

        // OsString variant matches exactly.
        let os_targets = vec![
            std::ffi::OsString::from("/games/demo.apk"),
            std::ffi::OsString::from("--fullscreen"),
        ];
        assert_eq!(
            lepton.build_command_argv_os("waitforexitandrun", &os_targets),
            Some((
                lepton_bin,
                vec![
                    std::ffi::OsString::from("--android"),
                    std::ffi::OsString::from("waitforexitandrun"),
                    std::ffi::OsString::from("/games/demo.apk"),
                    std::ffi::OsString::from("--fullscreen"),
                ]
            ))
        );

        // Fail-closed validation: empty verb when `%verb%` or classic fallback needs one,
        // control characters in verb, NUL in target_args, or missing/unsafe tool dir.
        assert_eq!(lepton.build_command_argv("", &target_apk), None);
        assert_eq!(classic.build_command_argv("", &target_exe), None);
        assert_eq!(lepton.build_command_argv("wait\nrun", &target_apk), None);
        assert_eq!(lepton.build_command_argv("wait\0run", &target_apk), None);
        assert_eq!(
            lepton.build_command_argv("waitforexitandrun", &["bad\0arg".into()]),
            None
        );
        let missing_tool = CompatTool {
            app_id: None,
            name: "missing".into(),
            display: "Missing".into(),
            dir: root.join("does-not-exist"),
            runtime_app: None,
        };
        assert_eq!(missing_tool.build_command_argv("waitforexitandrun", &target_exe), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn p04b_android_runtime_detection_and_target_compatibility_for_apk_and_explicit_tools() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-android-{}-{nonce}", std::process::id()));
        let compat_dir = root.join("compatibilitytools.d");
        let files_dir = root.join("targets");
        std::fs::create_dir_all(&files_dir).unwrap();

        let apk_path = files_dir.join("OdinGame.apk");
        let xapk_path = files_dir.join("Bundle.XAPK");
        let exe_path = files_dir.join("Game.exe");
        let pe_no_ext = files_dir.join("pe_binary");
        let elf_path = files_dir.join("native_game");
        let android_entry = files_dir.join("com.example.android_entry");
        let zip_path = files_dir.join("archive.zip");
        std::fs::write(&apk_path, b"PK\x03\x04fake-apk").unwrap();
        std::fs::write(&xapk_path, b"PK\x03\x04fake-xapk").unwrap();
        std::fs::write(&exe_path, b"MZ\x90\x00").unwrap();
        std::fs::write(&pe_no_ext, b"MZ\x90\x00").unwrap();
        std::fs::write(&elf_path, b"\x7fELF\x02\x01\x01\x00").unwrap();
        std::fs::write(&android_entry, b"android-entry").unwrap();
        std::fs::write(&zip_path, b"PK\x03\x04regular-zip").unwrap();

        assert!(is_android_package(&apk_path));
        assert!(is_android_package(&xapk_path));
        assert!(!is_android_package(&exe_path));
        assert!(!is_android_package(&zip_path));
        assert!(!is_android_package(&elf_path));

        assert!(is_windows_executable(&exe_path));
        assert!(is_windows_executable(&pe_no_ext));
        assert!(!is_windows_executable(&apk_path));
        assert!(!is_windows_executable(&elf_path));
        assert!(!is_windows_executable(&android_entry));

        // Tool 1: lepton_armada (from_oslist = android + --android)
        let lepton_dir = compat_dir.join("lepton-armada");
        std::fs::create_dir_all(&lepton_dir).unwrap();
        std::fs::write(lepton_dir.join("lepton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lepton_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "lepton_armada" { "install_path" "." "commandline" "/lepton --android %verb%" "from_oslist" "android" } } }"#,
        )
        .unwrap();

        // Tool 2: custom Android runner identified only via `--android` in toolmanifest.vdf
        let flag_dir = compat_dir.join("waydroid-runner");
        std::fs::create_dir_all(&flag_dir).unwrap();
        std::fs::write(flag_dir.join("runner"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            flag_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "waydroid_runner" { "install_path" "." } } }"#,
        )
        .unwrap();
        std::fs::write(
            flag_dir.join("toolmanifest.vdf"),
            r#""manifest" { "commandline" "/runner --android=1 %verb%" }"#,
        )
        .unwrap();

        // Tool 3: Proton (Windows-only)
        let proton_dir = compat_dir.join("GE-Proton10-34");
        std::fs::create_dir_all(&proton_dir).unwrap();
        std::fs::write(proton_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            proton_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-34" { "install_path" "." "from_oslist" "windows" } } }"#,
        )
        .unwrap();

        // Tool 4: Luxtorpeda (non-Proton Windows-to-Linux tool)
        let lux_dir = compat_dir.join("luxtorpeda");
        std::fs::create_dir_all(&lux_dir).unwrap();
        std::fs::write(lux_dir.join("luxtorpeda"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lux_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "luxtorpeda" { "install_path" "." "commandline" "/luxtorpeda %verb%" "from_oslist" "windows" } } }"#,
        )
        .unwrap();

        let tools = compat_tools_in(&root, [compat_dir]);
        let lepton = find_tool(&tools, "lepton_armada").unwrap();
        let waydroid = find_tool(&tools, "waydroid_runner").unwrap();
        let proton = find_tool(&tools, "GE-Proton10-34").unwrap();
        let lux = find_tool(&tools, "luxtorpeda").unwrap();

        assert!(lepton.is_android_runtime());
        assert_eq!(lepton.from_oslist(), vec!["android"]);
        assert!(waydroid.is_android_runtime());
        assert!(!proton.is_android_runtime());
        assert!(!lux.is_android_runtime());

        // Android packages (.apk/.xapk): accepted ONLY by Android runtimes.
        assert!(lepton.supports_target(&apk_path, false));
        assert!(lepton.supports_target(&apk_path, true));
        assert!(lepton.supports_target(&xapk_path, true));
        assert!(waydroid.supports_target(&apk_path, false));
        assert!(!proton.supports_target(&apk_path, false));
        assert!(!proton.supports_target(&apk_path, true));
        assert!(!lux.supports_target(&apk_path, true));

        // Non-Windows non-APK entries (e.g. Android launch entry / native binary):
        // wrapped ONLY when an explicit compat tool is configured.
        assert!(!lepton.supports_target(&android_entry, false));
        assert!(lepton.supports_target(&android_entry, true));
        assert!(!lux.supports_target(&elf_path, false));
        assert!(lux.supports_target(&elf_path, true));
        assert!(!proton.supports_target(&elf_path, false));
        assert!(proton.supports_target(&elf_path, true));

        // Windows executables: accepted by Proton / Luxtorpeda, rejected by Android-only runtime.
        assert!(proton.supports_target(&exe_path, false));
        assert!(proton.supports_target(&pe_no_ext, false));
        assert!(lux.supports_target(&exe_path, true));
        assert!(!lepton.supports_target(&exe_path, false));
        assert!(!lepton.supports_target(&exe_path, true));

        // Empty target always rejected.
        assert!(!lepton.supports_target(Path::new(""), true));

        // select_android_tool prefers lepton_armada, falls back to other Android runtime,
        // and never picks Windows Proton.
        assert_eq!(select_android_tool(tools.clone()).unwrap().name, "lepton_armada");
        let without_lepton: Vec<_> = tools.iter().filter(|t| t.name != "lepton_armada").cloned().collect();
        assert_eq!(select_android_tool(without_lepton).unwrap().name, "waydroid_runner");
        assert!(select_android_tool(vec![proton.clone(), lux.clone()]).is_none());

        // Automatic Windows tool selection still picks Proton, never Android runtimes.
        assert_eq!(select_tool(tools, None, true).unwrap().name, "GE-Proton10-34");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Reads this machine's Steam install when there is one (no assertions
    /// that depend on what's installed).
    #[test]
    #[ignore]
    fn lists_installed_tools() {
        let Some(root) = crate::find_steam_root() else { return };
        for t in compat_tools(&root) {
            println!("{} | {} | {} | runtime {:?}", t.name, t.display, t.dir.display(), t.runtime_app);
        }
        println!("default for 0: {:?}", tool_for(&root, 0).map(|t| t.name));
    }
}
