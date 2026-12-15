//! Read the installed original Decky frontend. A manifest name is an identity,
//! never a filesystem path. This code neither evaluates JS nor contacts Loader.
//! Only the desktop's trusted home and Linux /proc/self/fd are initial anchors.
use super::inventory::{self, MAX_METADATA, MAX_PLUGINS, Plugin};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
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
};

const MAX_SOURCE: u64 = 8 * 1024 * 1024;
const MAX_RESOURCE: u64 = 8 * 1024 * 1024;
const MAX_RESOURCES: usize = 512;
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
    ResourcePath,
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
            Self::ResourcePath => f.write_str("Unsupported Decky plugin resource path"),
            Self::ResourceLimit => f.write_str("Too many distinct Decky plugin resource requests"),
        }
    }
}
impl std::error::Error for Issue {}

pub(super) struct Bundle {
    pub source: String,
    pub sha256: String,
    installation: Installation,
    resources: Mutex<HashMap<String, (Key, [u8; 32])>>,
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

pub(super) struct Resource {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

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

fn load_in(home: &Path, plugin: &Plugin) -> Result<Bundle, Issue> {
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
        resources: Mutex::default(),
    })
}

impl Bundle {
    /// A single quoted JSON value for an isolated script, never executable
    /// source pasted into markup. JSON.parse recovers every original byte.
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
}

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
}

#[derive(PartialEq, Eq)]
struct Installation {
    home: PathBuf,
    // Always obtained from read_dir, never the inventory or the web view.
    leaf: OsString,
    keys: [Key; 6],
}

impl Installation {
    // Serving an asset must not rescan the plugin catalogue or accidentally
    // combine the old module with a newly installed version.
    fn resource(&self, path: &str) -> Result<Node, Issue> {
        let plugins = Node::plugins(&self.home)?;
        let folder = plugins.dir(&self.leaf, "directory")?;
        let mut dist = folder.dir("dist", "dist")?;
        if self.keys
            != [
                plugins.key,
                folder.key,
                folder.file(MANIFEST)?.key,
                folder.file(PACKAGE)?.key,
                dist.key,
                dist.file(ENTRY)?.key,
            ]
        {
            return Err(Issue::Changed);
        }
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

fn locate(home: &Path, expected: &Plugin) -> Result<(Installation, Node), Issue> {
    if !inventory::valid_label(&expected.name) {
        return Err(Issue::Invalid("name"));
    }
    let plugins = Node::plugins(home)?;
    let mut found = None;
    let mut directories = 0;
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
            other => other?,
        };
        let bytes = manifest.read(MAX_METADATA)?;
        let plugin = Plugin::parse(&bytes, None).ok_or(Issue::Invalid(MANIFEST))?;
        if plugin.name != expected.name {
            continue;
        }
        if found.is_some() {
            return Err(Issue::Ambiguous);
        }
        found = Some((leaf, folder, manifest.key, bytes));
    }
    let (leaf, folder, manifest, bytes) = found.ok_or(Issue::Missing("manifest name"))?;
    let package = folder.file(PACKAGE)?;
    let plugin = Plugin::parse(&bytes, Some(&package.read(MAX_METADATA)?)).ok_or(Issue::Invalid(MANIFEST))?;
    if plugin.version.is_none() {
        return Err(Issue::Invalid(PACKAGE));
    }
    if plugin.version != expected.version
        || plugin.root != expected.root
        || plugin.api_version != expected.api_version
        || (expected.loaded_version.is_some() && expected.loaded_version != plugin.version)
    {
        return Err(Issue::Changed);
    }
    let dist = folder.dir("dist", "dist")?;
    let entry = dist.file(ENTRY)?;
    let installation = Installation {
        home: home.to_owned(),
        leaf,
        keys: [plugins.key, folder.key, manifest, package.key, dist.key, entry.key],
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
}
