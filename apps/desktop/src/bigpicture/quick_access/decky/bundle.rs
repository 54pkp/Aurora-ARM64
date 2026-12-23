//! Read the installed original Decky frontend. A manifest name is an identity,
//! never a filesystem path. This code neither evaluates JS nor contacts Loader.
//! Only the desktop's trusted home and Linux /proc/self/fd are initial anchors.
use super::inventory::{self, MAX_METADATA, MAX_PLUGINS, Plugin};
#[cfg(test)]
use std::collections::HashMap;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsStr, OsString},
    fmt,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_SOURCE: u64 = 8 * 1024 * 1024;
#[cfg(test)]
const MAX_RESOURCE: u64 = 8 * 1024 * 1024;
#[cfg(test)]
const MAX_RESOURCES: usize = 512;
const MAX_GRANT_DEPTH: usize = 16;
const MAX_GRANT_DIRS: usize = 256;
const MAX_GRANT_ENTRIES: usize = 4096;
const MAX_GRANT_FILES: usize = 1024;
const MAX_GRANT_FILE_BYTES: u64 = 16 * 1024 * 1024;
// K09 hashes the installed Rust backend (`bin/backend`) on open and before
// trusted state. An unstripped release binary can exceed 16 MiB; keep a
// separate bounded limit so K07 grant limits do not shrink the bridge.
const MAX_BRIDGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_GRANT_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MANIFEST: &str = "plugin.json";
const PACKAGE: &str = "package.json";
const ENTRY: &str = "index.js";

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(super) enum Issue {
    Missing(&'static str),
    Access(&'static str),
    Unsafe(&'static str),
    Invalid(&'static str),
    Oversized(&'static str),
    Ambiguous,
    Changed,
    ScanLimit,
    #[cfg(test)]
    ResourcePath,
    #[cfg(test)]
    ResourceLimit,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(item) => write!(f, "Decky plugin {item} was not found"),
            Self::Access(item) => write!(f, "Cannot read Decky plugin {item}"),
            Self::Unsafe(item) => write!(f, "Unsafe link or unexpected file type for Decky plugin {item}"),
            Self::Invalid(item) => write!(f, "Invalid Decky plugin {item}"),
            Self::Oversized(item) => write!(f, "Decky plugin {item} exceeds the size limit"),
            Self::Ambiguous => f.write_str("Multiple Decky installations have this plugin name"),
            Self::Changed => f.write_str("Decky plugin changed. Refresh the plugin list and reopen it."),
            Self::ScanLimit => f.write_str("Cannot verify a unique Decky plugin within the scan limit"),
            #[cfg(test)]
            Self::ResourcePath => f.write_str("Unsupported Decky plugin resource path"),
            #[cfg(test)]
            Self::ResourceLimit => f.write_str("Too many distinct Decky plugin resource requests"),
        }
    }
}
impl std::error::Error for Issue {}

pub(super) struct Bundle {
    pub source: String,
    pub sha256: String,
    installation: Installation,
    #[cfg(test)]
    resources: Mutex<HashMap<String, (Key, [u8; 32])>>,
    grant: Mutex<GrantState>,
}

#[derive(Default)]
enum GrantState {
    #[default]
    Uncomputed,
    Valid(GrantCache),
    Invalid,
}

struct GrantCache {
    fingerprint: String,
    scanned_at: Option<(i64, i64)>,
    dirs: Vec<(Vec<OsString>, Key)>,
    files: Vec<(Vec<OsString>, Key, [u8; 32])>,
}

// Diagnostics never print source code, resource bytes or the home directory.
impl fmt::Debug for Bundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bundle")
            .field("bytes", &self.source.len())
            .field("sha256", &self.sha256)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
pub(super) struct Resource {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

#[cfg(test)]
impl fmt::Debug for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resource")
            .field("bytes", &self.bytes.len())
            .field("mime", &self.mime)
            .finish()
    }
}

pub(super) fn load(plugin: &Plugin) -> Result<Bundle, Issue> {
    let base = directories::BaseDirs::new().ok_or(Issue::Missing("home"))?;
    load_in(base.home_dir(), plugin)
}

pub(super) fn load_in(home: &Path, plugin: &Plugin) -> Result<Bundle, Issue> {
    let (installation, entry) = locate(home, plugin)?;
    let source = String::from_utf8(entry.read(MAX_SOURCE)?).map_err(|_| Issue::Invalid("dist/index.js UTF-8"))?;
    if source.trim().is_empty() {
        return Err(Issue::Invalid("dist/index.js"));
    }
    let sha256 = format!("{:x}", Sha256::digest(source.as_bytes()));
    // Check uniqueness again as well as all path bindings. A sibling manifest
    // may have acquired the same name in place without changing its directory.
    if locate(home, plugin)?.0 != installation {
        return Err(Issue::Changed);
    }
    Ok(Bundle {
        source,
        sha256,
        installation,
        #[cfg(test)]
        resources: Mutex::default(),
        grant: Mutex::default(),
    })
}

/// Test-only: write a minimal, valid installed plug-in into `home` and load it
/// through the real `load_in` path. Used by cross-module permit tests that need
/// a genuine host-derived grant fingerprint.
#[cfg(test)]
pub(super) fn fixture_install(home: &Path, name: &str, version: &str, root: bool) -> Option<(Plugin, Bundle)> {
    let leaf = name.to_ascii_lowercase().replace(' ', "-");
    let folder = home.join("homebrew/plugins").join(leaf);
    fs::create_dir_all(folder.join("dist")).ok()?;
    let flags = if root { r#","flags":["root"]"# } else { "" };
    let manifest = format!(r#"{{"name":"{name}","api_version":1{flags}}}"#);
    let package = format!(r#"{{"version":"{version}"}}"#);
    fs::write(folder.join(MANIFEST), manifest.as_bytes()).ok()?;
    fs::write(folder.join(PACKAGE), package.as_bytes()).ok()?;
    fs::write(folder.join("dist/index.js"), b"export default 1;").ok()?;
    let plugin = Plugin::parse(manifest.as_bytes(), Some(package.as_bytes()))?;
    let bundle = load_in(home, &plugin).ok()?;
    Some((plugin, bundle))
}

impl Bundle {
    /// Absolute, host-derived installation directory. Only the trusted home
    /// and the directory name obtained by `read_dir` are used.
    pub(super) fn plugin_dir(&self) -> PathBuf {
        self.installation.home.join("homebrew/plugins").join(&self.installation.leaf)
    }

    /// SHA-256 of one regular, non-linked file inside the verified plugin
    /// directory. Used by the trusted local-service declaration (K09) for
    /// launcher and backend content checks; any error returns None.
    pub(super) fn file_sha256(&self, parts: &[&str]) -> Option<String> {
        let root = self.installation.open_verified().ok()?;
        let names: Vec<OsString> = parts.iter().map(OsString::from).collect();
        let node = open_file_rel(&root.folder, &names).ok()?;
        let (digest, _) = node.hash_file(MAX_BRIDGE_FILE_BYTES).ok()?;
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        Some(out)
    }

    /// A single quoted JSON value for an isolated script, never executable
    /// source pasted into markup. JSON.parse recovers every original byte.
    #[cfg(test)]
    pub fn source_json(&self) -> String {
        serde_json::to_string(&self.source)
            .expect("serializing a UTF-8 string is infallible")
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029")
    }

    /// Dist-relative module or asset only. The caller must strip its own
    /// origin and reject encoded separators before passing a relative name.
    /// No external scheme, dot component, HTML document or host path is accepted.
    #[cfg(test)]
    pub fn resource(&self, path: &str) -> Result<Resource, Issue> {
        let mime = resource_type(path)?;
        let node = self.installation.resource(path)?;
        let bytes = node.read(MAX_RESOURCE)?;
        if self.installation.resource(path)?.key != node.key {
            return Err(Issue::Changed);
        }
        // A change deep inside dist/ need not touch the parent directory.
        // Pin every requested asset on first use without recursively scanning
        // unrequested subdirectories or keeping all resource bytes alive.
        let identity = (node.key, <[u8; 32]>::from(Sha256::digest(&bytes)));
        let mut seen = self.resources.lock().map_err(|_| Issue::Changed)?;
        if let Some(previous) = seen.get(path) {
            if *previous != identity {
                return Err(Issue::Changed);
            }
        } else {
            if seen.len() >= MAX_RESOURCES {
                return Err(Issue::ResourceLimit);
            }
            seen.insert(path.to_owned(), identity);
        }
        Ok(Resource { bytes, mime })
    }

    /// Stable 64-char lowercase SHA-256 hex binding the verified installed code
    /// (manifest, package, loaded dist/index.js, backend main.py, and packaged
    /// code). Re-checks bindings on later calls; any failure returns None so
    /// persistent grants are disabled while one-shot approval still works.
    pub fn grant_fingerprint(&self) -> Option<String> {
        let mut state = self.grant.lock().ok()?;
        match &mut *state {
            GrantState::Invalid => None,
            GrantState::Valid(cache) => match self.revalidate_grant(cache) {
                Ok(()) => Some(cache.fingerprint.clone()),
                Err(_) => {
                    *state = GrantState::Invalid;
                    None
                }
            },
            GrantState::Uncomputed => match self.compute_grant() {
                Ok(cache) => {
                    let fp = cache.fingerprint.clone();
                    *state = GrantState::Valid(cache);
                    Some(fp)
                }
                Err(_) => {
                    *state = GrantState::Invalid;
                    None
                }
            },
        }
    }

    fn compute_grant(&self) -> Result<GrantCache, Issue> {
        let scanned_at = now_unix();
        let entry_sha = decode_hex_sha256(&self.sha256).ok_or(Issue::Invalid(ENTRY))?;
        let root = self.installation.open_verified()?;
        if root.manifest.hash_file(MAX_METADATA)?.0 != self.installation.manifest_sha256
            || root.package.hash_file(MAX_METADATA)?.0 != self.installation.package_sha256
            || root.entry.hash_file(MAX_SOURCE)?.0 != entry_sha
        {
            return Err(Issue::Changed);
        }

        let core_bytes = root
            .manifest
            .key
            .len
            .saturating_add(root.package.key.len)
            .saturating_add(root.entry.key.len);
        if core_bytes > MAX_GRANT_TOTAL_BYTES {
            return Err(Issue::Oversized("grant"));
        }

        let mut scan = GrantScan {
            dirs: vec![(Vec::new(), root.folder.key)],
            files: Vec::new(),
            entries: 0,
            total_bytes: core_bytes,
            seen_core: 0,
            manifest_key: root.manifest.key,
            manifest_sha: self.installation.manifest_sha256,
            package_key: root.package.key,
            package_sha: self.installation.package_sha256,
            entry_key: root.entry.key,
            entry_sha,
        };
        let mut path = Vec::new();
        scan.walk(&root.folder, &mut path, false, 0)?;
        if scan.seen_core != 3 {
            return Err(Issue::Changed);
        }

        scan.files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut hasher = Sha256::new();
        hasher.update(b"decky-grant-v1\0");
        let mut files = Vec::with_capacity(scan.files.len());
        for (rel_bytes, parts, key, digest) in scan.files {
            hasher.update((rel_bytes.len() as u64).to_le_bytes());
            hasher.update(&rel_bytes);
            hasher.update(b"\0");
            hasher.update(digest);
            files.push((parts, key, digest));
        }

        // Revalidate root and every scanned directory and file key before
        // returning so an in-place write to an already scanned module cannot evade check.
        let after = self.installation.open_verified()?;
        verify_keys(&after.folder, &scan.dirs, &files)?;

        Ok(GrantCache {
            fingerprint: format!("{:x}", hasher.finalize()),
            scanned_at,
            dirs: scan.dirs,
            files,
        })
    }

    fn revalidate_grant(&self, cache: &mut GrantCache) -> Result<(), Issue> {
        let recheck_start = now_unix();
        let entry_sha = decode_hex_sha256(&self.sha256).ok_or(Issue::Invalid(ENTRY))?;
        let root = self.installation.open_verified()?;
        let mut any_dir_racy = false;
        for (parts, expected_key) in &cache.dirs {
            let key = if parts.is_empty() {
                root.folder.key
            } else {
                open_dir_rel(&root.folder, parts)?.key
            };
            if key != *expected_key {
                return Err(Issue::Changed);
            }
            if is_racy(key, cache.scanned_at) {
                any_dir_racy = true;
            }
        }
        if any_dir_racy {
            let fresh = self.compute_grant()?;
            if fresh.fingerprint != cache.fingerprint {
                return Err(Issue::Changed);
            }
            *cache = fresh;
            return Ok(());
        }
        let mut any_file_racy = false;
        if is_racy(root.entry.key, cache.scanned_at) {
            if root.entry.hash_file(MAX_SOURCE)?.0 != entry_sha {
                return Err(Issue::Changed);
            }
            any_file_racy = true;
        }
        for (parts, expected_key, expected_digest) in &cache.files {
            let node = open_file_rel(&root.folder, parts)?;
            if node.key != *expected_key {
                return Err(Issue::Changed);
            }
            if is_racy(node.key, cache.scanned_at) {
                if node.hash_file(MAX_GRANT_FILE_BYTES)?.0 != *expected_digest {
                    return Err(Issue::Changed);
                }
                any_file_racy = true;
            }
        }
        if any_file_racy {
            let after = self.installation.open_verified()?;
            verify_keys(&after.folder, &cache.dirs, &cache.files)?;
            cache.scanned_at = recheck_start;
        }
        Ok(())
    }
}

struct GrantScan {
    dirs: Vec<(Vec<OsString>, Key)>,
    files: Vec<(Vec<u8>, Vec<OsString>, Key, [u8; 32])>,
    entries: usize,
    total_bytes: u64,
    seen_core: u8,
    manifest_key: Key,
    manifest_sha: [u8; 32],
    package_key: Key,
    package_sha: [u8; 32],
    entry_key: Key,
    entry_sha: [u8; 32],
}

impl GrantScan {
    fn walk(&mut self, dir: &Node, prefix: &mut Vec<OsString>, in_dist: bool, depth: usize) -> Result<(), Issue> {
        if depth > MAX_GRANT_DEPTH {
            return Err(Issue::ScanLimit);
        }
        let mut names = Vec::new();
        for item in fs::read_dir(dir.handle()).map_err(|e| io_issue("grant", e))? {
            self.entries += 1;
            if self.entries > MAX_GRANT_ENTRIES {
                return Err(Issue::ScanLimit);
            }
            let item = item.map_err(|e| io_issue("grant", e))?;
            let ft = item.file_type().map_err(|e| io_issue("grant", e))?;
            names.push((item.file_name(), ft));
        }
        names.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        for (name, ft) in names {
            let raw = name.as_bytes();
            if ft.is_symlink() {
                return Err(Issue::Unsafe("grant"));
            }
            if ft.is_dir() {
                // Python bytecode caches are importable code too (a plugin can
                // load a hidden module or crafted pyc from __pycache__). Never
                // exempt any subtree from the content fingerprint; runtime
                // bytecode writes simply invalidate persistent grants.
                if self.dirs.len() >= MAX_GRANT_DIRS {
                    return Err(Issue::ScanLimit);
                }
                let child = dir.dir(&name, "grant directory")?;
                let child_in_dist = in_dist || (depth == 0 && raw == b"dist");
                prefix.push(name);
                self.dirs.push((prefix.clone(), child.key));
                self.walk(&child, prefix, child_in_dist, depth + 1)?;
                prefix.pop();
            } else if ft.is_file() {
                if self.files.len() >= MAX_GRANT_FILES {
                    return Err(Issue::ScanLimit);
                }
                let node = dir.child(&name, "grant file", false)?;
                let (key, digest) = if depth == 0 && raw == MANIFEST.as_bytes() {
                    if node.key != self.manifest_key {
                        return Err(Issue::Changed);
                    }
                    self.seen_core += 1;
                    (node.key, self.manifest_sha)
                } else if depth == 0 && raw == PACKAGE.as_bytes() {
                    if node.key != self.package_key {
                        return Err(Issue::Changed);
                    }
                    self.seen_core += 1;
                    (node.key, self.package_sha)
                } else if depth == 1 && in_dist && raw == ENTRY.as_bytes() {
                    if node.key != self.entry_key {
                        return Err(Issue::Changed);
                    }
                    self.seen_core += 1;
                    (node.key, self.entry_sha)
                } else {
                    let remaining = MAX_GRANT_TOTAL_BYTES.saturating_sub(self.total_bytes);
                    let (digest, len) = node.hash_file(MAX_GRANT_FILE_BYTES.min(remaining))?;
                    self.total_bytes = self.total_bytes.saturating_add(len);
                    (node.key, digest)
                };
                prefix.push(name);
                let rel_bytes = join_rel_bytes(prefix);
                self.files.push((rel_bytes, prefix.clone(), key, digest));
                prefix.pop();
            } else {
                return Err(Issue::Unsafe("grant"));
            }
        }
        Ok(())
    }
}

fn verify_keys(
    folder: &Node,
    dirs: &[(Vec<OsString>, Key)],
    files: &[(Vec<OsString>, Key, [u8; 32])],
) -> Result<(), Issue> {
    for (parts, expected_key) in dirs {
        let key = if parts.is_empty() {
            folder.key
        } else {
            open_dir_rel(folder, parts)?.key
        };
        if key != *expected_key {
            return Err(Issue::Changed);
        }
    }
    for (parts, expected_key, _) in files {
        if open_file_rel(folder, parts)?.key != *expected_key {
            return Err(Issue::Changed);
        }
    }
    Ok(())
}

fn decode_hex_sha256(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *slot = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

fn now_unix() -> Option<(i64, i64)> {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some((d.as_secs() as i64, d.subsec_nanos() as i64))
}

fn is_racy(key: Key, scanned_at: Option<(i64, i64)>) -> bool {
    let Some((now_s, _)) = scanned_at else {
        return true;
    };
    let recent = |ts: (i64, i64)| ts.0 >= now_s.saturating_sub(2);
    recent(key.modified) || recent(key.changed)
}

fn join_rel_bytes(parts: &[OsString]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push(b'/');
        }
        out.extend_from_slice(part.as_bytes());
    }
    out
}

fn open_dir_rel(root: &Node, parts: &[OsString]) -> Result<Node, Issue> {
    let Some((first, rest)) = parts.split_first() else {
        return Err(Issue::Invalid("grant"));
    };
    let mut cur = root.dir(first, "grant directory")?;
    for part in rest {
        cur = cur.dir(part, "grant directory")?;
    }
    Ok(cur)
}

fn open_file_rel(root: &Node, parts: &[OsString]) -> Result<Node, Issue> {
    let Some((last, dirs)) = parts.split_last() else {
        return Err(Issue::Invalid("grant"));
    };
    if dirs.is_empty() {
        return root.child(last, "grant file", false);
    }
    let dir = open_dir_rel(root, dirs)?;
    dir.child(last, "grant file", false)
}

#[cfg(test)]
fn resource_type(path: &str) -> Result<&'static str, Issue> {
    if path.len() > 512
        || path.split('/').count() > 8
        || path.split('/').any(|part| {
            part.is_empty()
                || part.starts_with('.')
                || part.len() > 128
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-@".contains(&b))
        })
    {
        return Err(Issue::ResourcePath);
    }
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("js" | "mjs") => Ok("text/javascript"),
        Some("css") => Ok("text/css"),
        Some("json") => Ok("application/json"),
        Some("png") => Ok("image/png"),
        Some("jpeg" | "jpg") => Ok("image/jpeg"),
        Some("webp") => Ok("image/webp"),
        Some("gif") => Ok("image/gif"),
        Some("avif") => Ok("image/avif"),
        Some("woff") => Ok("font/woff"),
        Some("woff2") => Ok("font/woff2"),
        Some("ttf") => Ok("font/ttf"),
        _ => Err(Issue::ResourcePath),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Key {
    dev: u64,
    ino: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for Key {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

// Hold an O_PATH descriptor before ever opening for data. In particular,
// an attacker cannot make opening a replaced FIFO block or open a device.
struct Node {
    fd: File,
    key: Key,
    label: &'static str,
}

fn io_issue(label: &'static str, error: io::Error) -> Issue {
    match error.raw_os_error() {
        Some(libc::ENOENT) => Issue::Missing(label),
        Some(libc::ELOOP | libc::ENOTDIR) => Issue::Unsafe(label),
        _ => Issue::Access(label),
    }
}

impl Node {
    fn plugins(home: &Path) -> Result<Self, Issue> {
        if !home.is_absolute() {
            return Err(Issue::Unsafe("home"));
        }
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(home)
            .map_err(|e| io_issue("home", e))?;
        Self::new(fd, "home", true)?
            .dir("homebrew", "homebrew")?
            .dir("plugins", "plugins")
    }

    fn new(fd: File, label: &'static str, directory: bool) -> Result<Self, Issue> {
        let m = fd.metadata().map_err(|e| io_issue(label, e))?;
        let valid = if directory {
            m.is_dir()
        } else {
            m.is_file() && m.nlink() == 1
        };
        if !valid {
            return Err(Issue::Unsafe(label));
        }
        Ok(Self {
            fd,
            key: Key::from(&m),
            label,
        })
    }

    fn child(&self, name: &OsStr, label: &'static str, directory: bool) -> Result<Self, Issue> {
        let name = name.as_bytes();
        if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') {
            return Err(Issue::Unsafe(label));
        }
        let name = CString::new(name).map_err(|_| Issue::Unsafe(label))?;
        // SAFETY: fd and the NUL-terminated single component are live for
        // this call. No O_CREAT/O_TMPFILE flag requires a mode argument.
        let fd = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                name.as_ptr(),
                libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(io_issue(label, io::Error::last_os_error()));
        }
        // SAFETY: successful openat returns a new, exclusively owned fd.
        Self::new(unsafe { File::from_raw_fd(fd) }, label, directory)
    }

    fn dir(&self, name: impl AsRef<OsStr>, label: &'static str) -> Result<Self, Issue> {
        self.child(name.as_ref(), label, true)
    }

    fn file(&self, name: &'static str) -> Result<Self, Issue> {
        self.child(OsStr::new(name), name, false)
    }

    fn handle(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))
    }

    fn read(&self, limit: u64) -> Result<Vec<u8>, Issue> {
        if self.key.len > limit {
            return Err(Issue::Oversized(self.label));
        }
        let data = File::open(self.handle()).map_err(|e| io_issue(self.label, e))?;
        let mut bytes = Vec::with_capacity(self.key.len as usize);
        (&data)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_issue(self.label, e))?;
        if bytes.len() as u64 > limit {
            return Err(Issue::Oversized(self.label));
        }
        let current = data.metadata().map_err(|e| io_issue(self.label, e))?;
        if current.nlink() != 1 || bytes.len() as u64 != self.key.len || Key::from(&current) != self.key {
            return Err(Issue::Changed);
        }
        Ok(bytes)
    }

    fn hash_file(&self, limit: u64) -> Result<([u8; 32], u64), Issue> {
        if self.key.len > limit {
            return Err(Issue::Oversized(self.label));
        }
        let mut data = File::open(self.handle()).map_err(|e| io_issue(self.label, e))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            let n = data.read(&mut buf).map_err(|e| io_issue(self.label, e))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > limit {
                return Err(Issue::Oversized(self.label));
            }
            hasher.update(&buf[..n]);
        }
        let current = data.metadata().map_err(|e| io_issue(self.label, e))?;
        if current.nlink() != 1 || total != self.key.len || Key::from(&current) != self.key {
            return Err(Issue::Changed);
        }
        Ok((<[u8; 32]>::from(hasher.finalize()), total))
    }
}

struct VerifiedRoot {
    folder: Node,
    manifest: Node,
    package: Node,
    entry: Node,
}

#[derive(PartialEq, Eq)]
struct Installation {
    home: PathBuf,
    // Always obtained from read_dir, never the inventory or the web view.
    leaf: OsString,
    keys: [Key; 6],
    manifest_sha256: [u8; 32],
    package_sha256: [u8; 32],
}

impl Installation {
    fn open_verified(&self) -> Result<VerifiedRoot, Issue> {
        let plugins = Node::plugins(&self.home)?;
        let folder = plugins.dir(&self.leaf, "directory")?;
        let manifest = folder.file(MANIFEST)?;
        let package = folder.file(PACKAGE)?;
        let dist = folder.dir("dist", "dist")?;
        let entry = dist.file(ENTRY)?;
        if self.keys != [plugins.key, folder.key, manifest.key, package.key, dist.key, entry.key] {
            return Err(Issue::Changed);
        }
        Ok(VerifiedRoot {
            folder,
            manifest,
            package,
            entry,
        })
    }

    // Serving an asset must not rescan the plugin catalogue or accidentally
    // combine the old module with a newly installed version.
    #[cfg(test)]
    fn resource(&self, path: &str) -> Result<Node, Issue> {
        let mut dist = self.open_verified()?.folder.dir("dist", "dist")?;
        let mut parts = path.rsplitn(2, '/');
        let name = parts.next().ok_or(Issue::ResourcePath)?;
        if let Some(prefix) = parts.next() {
            for part in prefix.split('/') {
                dist = dist.dir(part, "resource directory")?;
            }
        }
        dist.child(OsStr::new(name), "resource", false)
    }
}

/// Fail closed on incomplete metadata before opening the frontend.
fn check_target_metadata(expected: &Plugin, manifest: &[u8], package: &[u8]) -> Result<(), Issue> {
    let plugin = Plugin::parse(manifest, Some(package)).ok_or(Issue::Invalid(MANIFEST))?;
    if plugin.version.is_none() {
        return Err(Issue::Invalid(PACKAGE));
    }
    if plugin.name != expected.name
        || plugin.version != expected.version
        || plugin.root != expected.root
        || plugin.api_version != expected.api_version
        || (expected.loaded_version.is_some() && expected.loaded_version != plugin.version)
    {
        return Err(Issue::Changed);
    }
    Ok(())
}

fn locate(home: &Path, expected: &Plugin) -> Result<(Installation, Node), Issue> {
    if !inventory::displayable(&expected.name) {
        return Err(Issue::Invalid("name"));
    }
    let plugins = Node::plugins(home)?;
    let mut found = None;
    let mut directories = 0;
    let mut skipped_error = None;
    let entries = fs::read_dir(plugins.handle()).map_err(|e| io_issue("plugins", e))?;
    for (i, item) in entries.enumerate() {
        // Bound even a directory full of hidden files or broken entries.
        if i >= MAX_PLUGINS * 4 {
            return Err(Issue::ScanLimit);
        }
        let item = item.map_err(|e| io_issue("plugins", e))?;
        let leaf = item.file_name();
        if leaf.as_bytes().starts_with(b".") || !item.file_type().map_err(|e| io_issue("directory", e))?.is_dir() {
            continue;
        }
        directories += 1;
        if directories > MAX_PLUGINS {
            return Err(Issue::ScanLimit);
        }
        let folder = plugins.dir(&leaf, "directory")?;
        let manifest = match folder.file(MANIFEST) {
            Err(Issue::Missing(_)) => continue,
            // One unrelated broken/linked plugin must not block every other
            // plugin; the inventory already skips such directories.
            Err(err) => {
                skipped_error.get_or_insert(err);
                continue;
            }
            other => other?,
        };
        let bytes = match manifest.read(MAX_METADATA) {
            Ok(bytes) => bytes,
            Err(err) => {
                skipped_error.get_or_insert(err);
                continue;
            }
        };
        let Some(plugin) = Plugin::parse(&bytes, None) else {
            skipped_error.get_or_insert(Issue::Invalid(MANIFEST));
            continue;
        };
        if plugin.name != expected.name {
            continue;
        }
        if found.is_some() {
            return Err(Issue::Ambiguous);
        }
        found = Some((leaf, folder, manifest.key, bytes));
    }
    let (leaf, folder, manifest, bytes) = found
        .ok_or_else(|| skipped_error.unwrap_or(Issue::Missing("manifest name")))?;
    let package = folder.file(PACKAGE)?;
    let package_bytes = package.read(MAX_METADATA)?;
    check_target_metadata(expected, &bytes, &package_bytes)?;
    let dist = folder.dir("dist", "dist")?;
    let entry = dist.file(ENTRY)?;
    let installation = Installation {
        home: home.to_owned(),
        leaf,
        keys: [plugins.key, folder.key, manifest, package.key, dist.key, entry.key],
        manifest_sha256: <[u8; 32]>::from(Sha256::digest(&bytes)),
        package_sha256: <[u8; 32]>::from(Sha256::digest(&package_bytes)),
    };
    Ok((installation, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const FRONTEND: &str = "\u{feff}export default \"</script><script>alert('hi')&中文\u{2028}\u{2029}\";\r\n";
    const DESCRIPTION: &[u8] = br#"{"name":"App + One","api_version":1,"flags":["root"]}"#;
    const VERSION: &[u8] = br#"{"name":"not-the-manifest-name","version":"1.2.3","main":"../forbidden.js"}"#;

    struct Fixture {
        home: TempDir,
        folder: PathBuf,
        plugin: Plugin,
    }

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let folder = home.path().join("homebrew/plugins/independent-folder");
            fs::create_dir_all(folder.join("dist/assets")).unwrap();
            fs::write(folder.join(MANIFEST), DESCRIPTION).unwrap();
            fs::write(folder.join(PACKAGE), VERSION).unwrap();
            fs::write(folder.join("dist/index.js"), FRONTEND).unwrap();
            fs::write(folder.join("dist/assets/part.mjs"), b"export default 1").unwrap();
            Self {
                home,
                folder,
                plugin: Plugin::parse(DESCRIPTION, Some(VERSION)).unwrap(),
            }
        }

        fn load(&self) -> Result<Bundle, Issue> {
            load_in(self.home.path(), &self.plugin)
        }
    }

    #[test]
    fn original_module_is_round_tripped_as_data_and_does_not_need_loader() {
        let f = Fixture::new();
        let b = f.load().unwrap();
        assert_eq!(b.source, FRONTEND);
        assert_eq!(b.sha256, format!("{:x}", Sha256::digest(FRONTEND.as_bytes())));
        let json = b.source_json();
        assert!(!json.contains(['<', '>', '&', '\u{2028}', '\u{2029}']));
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), FRONTEND);
        assert_eq!(b.resource("index.js").unwrap().bytes, FRONTEND.as_bytes());
        let chunk = b.resource("assets/part.mjs").unwrap();
        assert_eq!(chunk.mime, "text/javascript");
        assert_eq!(chunk.bytes, b"export default 1");
    }

    #[test]
    fn names_are_not_paths_and_only_direct_children_are_plugins() {
        let mut f = Fixture::new();
        for name in [
            "homebrew/plugins/.hidden",
            "homebrew/plugins/group/nested",
            "homebrew/elsewhere",
        ] {
            let path = f.home.path().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(MANIFEST), DESCRIPTION).unwrap();
        }
        assert!(f.load().is_ok());
        for name in ["independent-folder", "../elsewhere", "not-the-manifest-name", "app + one"] {
            f.plugin.name = name.into();
            assert_eq!(f.load().err(), Some(Issue::Missing("manifest name")));
        }
        assert_eq!(load_in(Path::new("."), &f.plugin).err(), Some(Issue::Unsafe("home")));
    }

    #[test]
    fn duplicate_manifest_wins_over_folder_order_and_package_version() {
        let f = Fixture::new();
        let other = f.folder.with_file_name("older");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(MANIFEST), DESCRIPTION).unwrap();
        fs::write(other.join(PACKAGE), br#"{"version":"0.9"}"#).unwrap();
        assert_eq!(f.load().err(), Some(Issue::Ambiguous));
    }

    #[test]
    fn malformed_or_linked_unrelated_manifests_do_not_block_the_target_plugin() {
        let f = Fixture::new();
        let bad = f.folder.with_file_name("broken-sibling");
        fs::create_dir(&bad).unwrap();
        fs::write(bad.join(MANIFEST), b"{not-json").unwrap();

        let linked = f.folder.with_file_name("linked-sibling");
        fs::create_dir(&linked).unwrap();
        let decoy = f.home.path().join("decoy.json");
        fs::write(&decoy, DESCRIPTION).unwrap();
        symlink(&decoy, linked.join(MANIFEST)).unwrap();

        // The target loads normally; only the target's own manifest may fail hard.
        let b = f.load().unwrap();
        assert_eq!(b.source, FRONTEND);
        assert!(b.grant_fingerprint().is_some());
    }

    #[test]
    fn invalid_target_metadata_is_not_a_valid_frontend_identity() {
        let plugin = Plugin::parse(DESCRIPTION, Some(VERSION)).unwrap();
        assert_eq!(check_target_metadata(&plugin, b"{", VERSION), Err(Issue::Invalid(MANIFEST)));
        for bad_package in [b"{".as_slice(), b"{}", br#"{"version":""}"#] {
            assert_eq!(check_target_metadata(&plugin, DESCRIPTION, bad_package), Err(Issue::Invalid(PACKAGE)));
        }
        assert_eq!(check_target_metadata(&plugin, DESCRIPTION, VERSION), Ok(()));
    }

    #[test]
    fn corrupt_target_metadata_cannot_yield_a_bundle_and_repair_is_local() {
        for (name, valid) in [(MANIFEST, DESCRIPTION), (PACKAGE, VERSION)] {
            let f = Fixture::new();
            fs::write(f.folder.join(name), b"{").unwrap();
            assert!(f.load().is_err(), "broken {name} must not produce frontend bytes");
            fs::write(f.folder.join(name), valid).unwrap();
            assert_eq!(f.load().unwrap().source, FRONTEND);
        }
    }

    #[test]
    fn checked_identity_includes_privileges_api_and_both_version_claims() {
        let f = Fixture::new();
        for i in 0..4 {
            let mut stale = f.plugin.clone();
            match i {
                0 => stale.api_version = Some(2),
                1 => stale.root = false,
                2 => stale.loaded_version = Some("other".into()),
                _ => stale.version = None,
            }
            assert_eq!(load_in(f.home.path(), &stale).err(), Some(Issue::Changed));
        }
    }

    #[test]
    fn links_are_not_followed_at_any_component() {
        for item in [
            "homebrew",
            "homebrew/plugins",
            "homebrew/plugins/independent-folder",
            "homebrew/plugins/independent-folder/plugin.json",
            "homebrew/plugins/independent-folder/package.json",
            "homebrew/plugins/independent-folder/dist",
            "homebrew/plugins/independent-folder/dist/index.js",
        ] {
            let f = Fixture::new();
            let path = f.home.path().join(item);
            let real = f.home.path().join("elsewhere");
            fs::rename(&path, &real).unwrap();
            symlink(&real, &path).unwrap();
            assert!(f.load().is_err(), "{item}");
        }
        let f = Fixture::new();
        fs::hard_link(f.folder.join("dist/index.js"), f.home.path().join("second")).unwrap();
        assert_eq!(f.load().err(), Some(Issue::Unsafe(ENTRY)));
    }

    #[test]
    fn fifo_and_directory_cannot_be_read_as_source() {
        let f = Fixture::new();
        let path = f.folder.join("dist/index.js");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(f.load().err(), Some(Issue::Unsafe(ENTRY)));
        fs::remove_dir(&path).unwrap();
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a live test-owned path, NUL terminated for libc.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(f.load().err(), Some(Issue::Unsafe(ENTRY)));
    }

    #[test]
    fn metadata_and_source_must_be_valid_and_bounded() {
        for (item, limit) in [
            (MANIFEST, MAX_METADATA),
            (PACKAGE, MAX_METADATA),
            ("dist/index.js", MAX_SOURCE),
        ] {
            let f = Fixture::new();
            let path = f.folder.join(item);
            File::create(&path).unwrap().set_len(limit + 1).unwrap();
            assert!(matches!(f.load(), Err(Issue::Oversized(_))));
            fs::write(&path, [0xff]).unwrap();
            assert!(matches!(f.load(), Err(Issue::Invalid(_))));
            fs::write(&path, b" ").unwrap();
            assert!(matches!(f.load(), Err(Issue::Invalid(_))));
        }
    }

    #[test]
    fn relative_asset_allowlist_rejects_paths_urls_and_links() {
        let f = Fixture::new();
        let dist = f.folder.join("dist");
        symlink(f.folder.join(MANIFEST), dist.join("assets/fake.json")).unwrap();
        symlink(f.folder.clone(), dist.join("other")).unwrap();
        File::create(dist.join("huge.png"))
            .unwrap()
            .set_len(MAX_RESOURCE + 1)
            .unwrap();
        let b = f.load().unwrap();
        for item in [
            "",
            "../plugin.json",
            "/index.js",
            "a//b.js",
            "a/./b.js",
            "a/.hidden.js",
            "a/../../b.js",
            "file:///x.js",
            "https://test/a.css",
            "a%2Fb.js",
            "%2E%2E/x.js",
            "x.js?query",
            "x.js#frag",
            "x\\y.js",
            "x\0.js",
            "a.py",
            "a.html",
            "a.svg",
            "assets",
            "1/2/3/4/5/6/7/8/i.js",
        ] {
            assert_eq!(b.resource(item).err(), Some(Issue::ResourcePath), "{item:?}");
        }
        assert!(matches!(b.resource("assets/fake.json"), Err(Issue::Unsafe(_))));
        assert!(matches!(b.resource("other/plugin.json"), Err(Issue::Unsafe(_))));
        assert!(matches!(b.resource("huge.png"), Err(Issue::Oversized(_))));
    }

    #[test]
    fn replacement_and_in_place_mutation_invalidate_existing_access() {
        for item in [MANIFEST, PACKAGE, "dist/index.js"] {
            let f = Fixture::new();
            let b = f.load().unwrap();
            let original = f.folder.join(item);
            let replacement = f.home.path().join("replacement");
            fs::copy(&original, &replacement).unwrap();
            fs::rename(replacement, original).unwrap();
            assert_eq!(b.resource("assets/part.mjs").err(), Some(Issue::Changed));
        }
        let f = Fixture::new();
        let b = f.load().unwrap();
        let (_, pinned) = locate(f.home.path(), &f.plugin).unwrap();
        fs::write(f.folder.join("dist/index.js"), b"export default 2").unwrap();
        assert_eq!(pinned.read(MAX_SOURCE).err(), Some(Issue::Changed));
        assert_eq!(b.resource("assets/part.mjs").err(), Some(Issue::Changed));
    }

    #[test]
    fn nested_asset_identity_is_bound_on_first_use() {
        let f = Fixture::new();
        let b = f.load().unwrap();
        let path = "assets/part.mjs";
        assert_eq!(b.resource(path).unwrap().bytes, b.resource(path).unwrap().bytes);
        fs::write(f.folder.join("dist/assets/part.mjs"), b"export default 2").unwrap();
        assert_eq!(b.resource(path).unwrap_err(), Issue::Changed);
        assert!(f.load().unwrap().resource(path).is_ok());
    }

    #[test]
    fn truncated_scans_never_certify_uniqueness() {
        let f = Fixture::new();
        for i in 0..MAX_PLUGINS {
            fs::create_dir(f.folder.with_file_name(format!("d-{i}"))).unwrap();
        }
        assert_eq!(f.load().err(), Some(Issue::ScanLimit));
    }

    #[test]
    fn grant_fingerprint_binds_copies_and_every_python_cache_file() {
        let f = Fixture::new();
        fs::write(f.folder.join("main.py"), b"class Plugin:\n    pass\n").unwrap();
        fs::create_dir_all(f.folder.join("py_modules")).unwrap();
        fs::write(f.folder.join("py_modules/helper.py"), b"VALUE = 1\n").unwrap();
        fs::create_dir_all(f.folder.join("__pycache__")).unwrap();
        fs::create_dir_all(f.folder.join("py_modules/__pycache__")).unwrap();
        fs::write(f.folder.join("__pycache__/main.cpython-312.pyc"), b"bytecode").unwrap();
        fs::write(f.folder.join("py_modules/__pycache__/helper.pyc"), b"bytecode2").unwrap();
        let mut b = f.load().unwrap();
        let fp = b.grant_fingerprint().unwrap();
        assert_eq!(fp.len(), 64);
        assert!(fp.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        // Source is moved out before serving; fingerprint must still work via bundle.sha256.
        let _taken = std::mem::take(&mut b.source);
        assert!(b.source.is_empty());
        assert_eq!(b.grant_fingerprint().as_deref(), Some(fp.as_str()));

        // Independent home, renamed plugin directory, fresh inodes/timestamps,
        // and the same __pycache__ contents must produce the same fingerprint.
        let other_home = tempfile::tempdir().unwrap();
        let other_folder = other_home.path().join("homebrew/plugins/renamed-copy");
        fs::create_dir_all(other_folder.join("dist/assets")).unwrap();
        fs::create_dir_all(other_folder.join("py_modules/__pycache__")).unwrap();
        fs::create_dir_all(other_folder.join("__pycache__")).unwrap();
        fs::write(other_folder.join(MANIFEST), DESCRIPTION).unwrap();
        fs::write(other_folder.join(PACKAGE), VERSION).unwrap();
        fs::write(other_folder.join("dist/index.js"), FRONTEND).unwrap();
        fs::write(other_folder.join("dist/assets/part.mjs"), b"export default 1").unwrap();
        fs::write(other_folder.join("main.py"), b"class Plugin:\n    pass\n").unwrap();
        fs::write(other_folder.join("py_modules/helper.py"), b"VALUE = 1\n").unwrap();
        fs::write(other_folder.join("__pycache__/main.cpython-312.pyc"), b"bytecode").unwrap();
        fs::write(other_folder.join("py_modules/__pycache__/helper.pyc"), b"bytecode2").unwrap();

        let b2 = load_in(other_home.path(), &f.plugin).unwrap();
        assert_eq!(b2.grant_fingerprint().as_deref(), Some(fp.as_str()));

        // Changing only a bytecode cache file must invalidate the fingerprint.
        fs::write(other_folder.join("__pycache__/main.cpython-312.pyc"), b"changed").unwrap();
        assert_eq!(b2.grant_fingerprint(), None);
        let fp2 = load_in(other_home.path(), &f.plugin).unwrap().grant_fingerprint().unwrap();
        assert_ne!(fp, fp2);

        // Adding a hidden importable module under __pycache__ must change it too.
        fs::write(other_folder.join("__pycache__/hidden.py"), b"print(1)\n").unwrap();
        let fp3 = load_in(other_home.path(), &f.plugin).unwrap().grant_fingerprint().unwrap();
        assert_ne!(fp2, fp3);

        // Removing a cache file is also a content change.
        fs::remove_file(other_folder.join("py_modules/__pycache__/helper.pyc")).unwrap();
        let fp4 = load_in(other_home.path(), &f.plugin).unwrap().grant_fingerprint().unwrap();
        assert_ne!(fp3, fp4);
    }

    #[test]
    fn grant_fingerprint_binds_named_subtrees_and_standalone_pyc() {
        for rel in [
            "runtime/hook.py",
            "data/helper.py",
            "settings/mod.py",
            "standalone.pyc",
            "__pycache__/hidden.py",
            "py_modules/__pycache__/helper.cpython-312.pyc",
        ] {
            let f = Fixture::new();
            let full = f.folder.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, b"code_v1").unwrap();
            let b = f.load().unwrap();
            let fp1 = b.grant_fingerprint().unwrap();
            // Same-length in-place mutation inside named subtree or standalone .pyc must invalidate.
            fs::write(&full, b"code_v2").unwrap();
            assert_eq!(b.grant_fingerprint(), None, "{rel}");
            let fp2 = f.load().unwrap().grant_fingerprint().unwrap();
            assert_ne!(fp1, fp2, "{rel}");
        }
    }

    #[test]
    fn grant_fingerprint_advances_scanned_at_and_revalidates_scanned_keys() {
        let f = Fixture::new();
        fs::write(f.folder.join("main.py"), b"VALUE = 1\n").unwrap();
        let b = f.load().unwrap();
        let fp = b.grant_fingerprint().unwrap();

        // Simulate an older scanned_at timestamp; recheck must advance scanned_at.
        {
            let mut state = b.grant.lock().unwrap();
            let GrantState::Valid(cache) = &mut *state else { panic!() };
            cache.scanned_at = Some((0, 0));
        }
        assert_eq!(b.grant_fingerprint().as_deref(), Some(fp.as_str()));
        {
            let state = b.grant.lock().unwrap();
            let GrantState::Valid(cache) = &*state else { panic!() };
            assert!(cache.scanned_at.is_some_and(|(secs, _)| secs > 0));
            // Verify verify_keys catches an in-place change to an already scanned module.
            let root = b.installation.open_verified().unwrap();
            assert!(verify_keys(&root.folder, &cache.dirs, &cache.files).is_ok());
            fs::write(f.folder.join("main.py"), b"VALUE = 222\n").unwrap();
            assert_eq!(verify_keys(&root.folder, &cache.dirs, &cache.files), Err(Issue::Changed));
        }

        let key = Key { dev: 1, ino: 1, len: 10, modified: (1000, 0), changed: (1000, 0) };
        assert!(is_racy(key, None));
        assert!(is_racy(key, Some((1000, 0))));
        assert!(is_racy(key, Some((1002, 0))));
        assert!(!is_racy(key, Some((1003, 0))));
    }

    #[test]
    fn grant_fingerprint_invalidates_on_in_place_and_replacement_changes() {
        for item in [MANIFEST, PACKAGE, "dist/index.js"] {
            let f = Fixture::new();
            let b = f.load().unwrap();
            let original = f.folder.join(item);
            let replacement = f.home.path().join("replacement");
            fs::copy(&original, &replacement).unwrap();
            fs::rename(replacement, &original).unwrap();
            assert_eq!(b.grant_fingerprint(), None, "rename {item}");
        }

        // Same-length in-place mutation of core files before first fingerprint call.
        {
            let f = Fixture::new();
            let b = f.load().unwrap();
            let mutated = FRONTEND.replacen("alert('hi')", "alert('no')", 1);
            assert_eq!(mutated.len(), FRONTEND.len());
            fs::write(f.folder.join("dist/index.js"), &mutated).unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // Same-length in-place mutation of backend main.py after initial fingerprint.
        {
            let f = Fixture::new();
            fs::write(f.folder.join("main.py"), b"def run(): return 1\n").unwrap();
            let b = f.load().unwrap();
            let fp1 = b.grant_fingerprint().unwrap();
            fs::write(f.folder.join("main.py"), b"def run(): return 2\n").unwrap();
            assert_eq!(b.grant_fingerprint(), None);
            let fp2 = f.load().unwrap().grant_fingerprint().unwrap();
            assert_ne!(fp1, fp2);
        }

        // Same-length in-place mutation of nested dist asset and newly added backend module.
        {
            let f = Fixture::new();
            let b = f.load().unwrap();
            let fp1 = b.grant_fingerprint().unwrap();
            fs::write(f.folder.join("dist/assets/part.mjs"), b"export default 2").unwrap();
            assert_eq!(b.grant_fingerprint(), None);
            let fp2 = f.load().unwrap().grant_fingerprint().unwrap();
            assert_ne!(fp1, fp2);

            let b2 = f.load().unwrap();
            assert_eq!(b2.grant_fingerprint().as_deref(), Some(fp2.as_str()));
            fs::create_dir_all(f.folder.join("py_modules")).unwrap();
            fs::write(f.folder.join("py_modules/extra.py"), b"X = 1\n").unwrap();
            assert_eq!(b2.grant_fingerprint(), None);
            let fp3 = f.load().unwrap().grant_fingerprint().unwrap();
            assert_ne!(fp2, fp3);
        }
    }

    #[test]
    fn grant_fingerprint_rejects_unsafe_entries_while_preserving_oneshot_load() {
        // Symlinked main.py disables persistent grants only; load() still succeeds.
        {
            let f = Fixture::new();
            let target = f.home.path().join("outside.py");
            fs::write(&target, b"print(1)\n").unwrap();
            symlink(&target, f.folder.join("main.py")).unwrap();
            let b = f.load().unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // Symlinked packaged directory disables persistent grants only.
        {
            let f = Fixture::new();
            let target = f.home.path().join("outside_dir");
            fs::create_dir(&target).unwrap();
            symlink(&target, f.folder.join("py_modules")).unwrap();
            let b = f.load().unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // Hardlinked backend file disables persistent grants only.
        {
            let f = Fixture::new();
            fs::write(f.folder.join("main.py"), b"print(1)\n").unwrap();
            fs::hard_link(f.folder.join("main.py"), f.home.path().join("hard.py")).unwrap();
            let b = f.load().unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // FIFO backend file disables persistent grants only.
        {
            let f = Fixture::new();
            let fifo = f.folder.join("main.py");
            let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            // SAFETY: live test-owned path, NUL terminated for libc.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            let b = f.load().unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // Oversized packaged file disables persistent grants only.
        {
            let f = Fixture::new();
            File::create(f.folder.join("main.py"))
                .unwrap()
                .set_len(MAX_GRANT_FILE_BYTES + 1)
                .unwrap();
            let b = f.load().unwrap();
            assert_eq!(b.grant_fingerprint(), None);
        }

        // Corrupted bundle.sha256 fails closed.
        {
            let f = Fixture::new();
            let mut b = f.load().unwrap();
            b.sha256 = "not-a-sha256".into();
            assert_eq!(b.grant_fingerprint(), None);
        }
    }
}
