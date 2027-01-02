//! Steam's shader cache for games we start (Linux).
//!
//! Steam keeps a per-game folder, `<library>/steamapps/shadercache/<app>`:
//! Vulkan pipelines in Fossilize databases (`fozpipelinesv6/`, downloaded by
//! shader pre-caching or recorded while playing) and the GPU driver's own
//! cache built from them (`nvidiav1/` for NVIDIA, Mesa's files at the top).
//! Games only use it when started with the environment Steam gives them,
//! which [`apply_env`] reproduces.
//!
//! [`compile`] is Steam's "Processing Vulkan shaders" before launch: it runs
//! Valve's own `fossilize_replay` (from the user's Steam install) over the
//! databases with the same environment, so the driver stores the compiled
//! pipelines where the game will look for them.

use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Compile a game's shaders before it starts (Settings > Downloads). On by
/// default, like Steam.
static PRECOMPILE: AtomicBool = AtomicBool::new(true);

const ARM_HOST: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));

pub fn set_precompile(on: bool) {
    PRECOMPILE.store(on, Ordering::Relaxed);
}

pub fn precompile() -> bool {
    PRECOMPILE.load(Ordering::Relaxed)
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "invalid private shader cache")
}

// Only store's authenticated process/app scope can select a private root.
// An active scope without a matching generation is never the ordinary route.
fn checked_root(active: bool, root: io::Result<Option<PathBuf>>, app_id: model::AppId) -> io::Result<Option<PathBuf>> {
    match (active, root?) {
        (false, None) => Ok(None),
        (true, Some(root)) if app_id != 0 && root.is_absolute() && root.file_name().is_some()
            && root.to_str().is_some() && !root.starts_with("/proc") && !root.starts_with("/dev/fd")
            && !root.components().any(|c| c == std::path::Component::ParentDir) => Ok(Some(root)),
        _ => Err(denied()),
    }
}

fn play_root(app_id: model::AppId) -> io::Result<Option<PathBuf>> {
    checked_root(crate::store::qa_play_active(), crate::store::qa_play_root(app_id), app_id)
}

/// Location only. In explicit private play the install path is never consulted.
pub fn cache_dir(install_dir: &Path, app_id: model::AppId) -> Option<PathBuf> {
    match play_root(app_id).ok()? {
        Some(root) => Some(root.join("shadercache").join(app_id.to_string())),
        None => library_cache_dir(install_dir, app_id),
    }
}

/// Ordinary Steam behavior for a game installed in `<library>/steamapps/common/<dir>`.
fn library_cache_dir(install_dir: &Path, app_id: model::AppId) -> Option<PathBuf> {
    if !ARM_HOST {
        let steamapps = install_dir.parent()?.parent()?;
        return Some(steamapps.join("shadercache").join(app_id.to_string()));
    }
    arm_cache_dir(install_dir, app_id)
}

fn arm_cache_dir(install_dir: &Path, app_id: model::AppId) -> Option<PathBuf> {
    // Match the single install folder accepted by local's manifest reader.
    // Never derive a writable cache from an arbitrary pair of parents.
    if app_id == 0
        || !install_dir.is_absolute()
        || install_dir.components().any(|part| part == std::path::Component::ParentDir)
        || !local::is_valid_folder_name(install_dir.file_name()?.to_str()?)
    {
        return None;
    }
    let common = install_dir.parent()?;
    let steamapps = common.parent()?;
    // env_vars uses display strings, so avoid lossy aliases for library paths.
    steamapps.to_str()?;
    if !common.file_name()?.to_str()?.eq_ignore_ascii_case("common")
        || !steamapps.file_name()?.to_str()?.eq_ignore_ascii_case("steamapps")
    {
        return None;
    }
    Some(steamapps.join("shadercache").join(app_id.to_string()))
}

/// The variables Steam sets so the GPU driver reads and writes the game's
/// shader cache (names from Valve's engine; values as Steam uses them).
fn env_vars(cache: &Path) -> Vec<(&'static str, String)> {
    let dir = cache.display().to_string();
    vec![
        ("STEAM_COMPAT_SHADER_PATH", dir.clone()),
        // NVIDIA: the driver's cache lives in nvidiav1/GLCache/<driver>/<gpu>/.
        ("__GL_SHADER_DISK_CACHE", "1".into()),
        ("__GL_SHADER_DISK_CACHE_PATH", cache.join("nvidiav1").display().to_string()),
        ("__GL_SHADER_DISK_CACHE_APP_NAME", "steamapp_shader_cache".into()),
        ("__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME", "steam_shader_cache;steamapp_merged_shader_cache".into()),
        ("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1".into()),
        // Mesa (AMD, Intel).
        ("MESA_SHADER_CACHE_DIR", dir.clone()),
        ("MESA_GLSL_CACHE_DIR", dir.clone()),
        ("MESA_DISK_CACHE_SINGLE_FILE", "1".into()),
        ("MESA_DISK_CACHE_READ_ONLY_FOZ_DBS", "steam_cache,steam_precompiled".into()),
        ("DXVK_STATE_CACHE_PATH", cache.join("DXVK_state_cache").display().to_string()),
    ]
}

// The two Mesa names are aliases. Supplying a default for the other
// spelling can silently redirect an explicitly configured cache.
fn arm_defaults(cache: &Path, set: impl Fn(&str) -> bool) -> Vec<(&'static str, String)> {
    let mesa = set("MESA_SHADER_CACHE_DIR") || set("MESA_GLSL_CACHE_DIR");
    let mut vars = env_vars(cache);
    vars.retain(|&(key, _)| match key {
        "MESA_SHADER_CACHE_DIR" | "MESA_GLSL_CACHE_DIR" => !mesa,
        _ => !set(key),
    });
    vars
}

fn arm_env(cache: &Path) -> Vec<(&'static str, String)> {
    arm_defaults(cache, |key| std::env::var_os(key).is_some())
}

// The producer pins the private generation and pre-creates shadercache/ (0700).
// Create only fixed children relative to checked descriptors; never mkdir_all
// through a pathname supplied by a game/library. A used/aliased tree is not a
// fresh launch: reject it rather than pruning, repairing or reusing it.
#[cfg(target_os = "linux")]
fn prepare_private(root: &Path, app_id: model::AppId) -> io::Result<PathBuf> {
    use rustix::fs::{openat2, mkdirat, Mode, OFlags, ResolveFlags, CWD};
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::from_bits_truncate(0o700);
    let beneath = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    // SAFETY: geteuid takes no arguments, and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let owned = |file: File| -> io::Result<File> {
        let meta = file.metadata()?;
        if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o7777 == 0o700 {
            Ok(file)
        } else {
            Err(denied())
        }
    };
    let child = |parent: &File, name: &str, create: bool| -> io::Result<File> {
        if create {
            match mkdirat(parent, name, mode) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        owned(openat2(parent, name, flags, Mode::empty(), beneath)?.into())
    };
    let open_root = || -> io::Result<File> {
        owned(openat2(CWD, root, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)?.into())
    };
    // /proc/self/fd here is for parent-only reads, never exported to the game.
    let entries = |file: &File| std::fs::read_dir(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let root_fd = open_root()?;
    let shaders = child(&root_fd, "shadercache", false)?;
    let id = app_id.to_string();
    let app = child(&shaders, &id, true)?;
    for entry in entries(&app)? {
        let name = entry?.file_name();
        if name != "nvidiav1" && name != "DXVK_state_cache" { return Err(denied()); }
    }
    for name in ["nvidiav1", "DXVK_state_cache"] {
        let dir = child(&app, name, true)?;
        if entries(&dir)?.next().transpose()?.is_some() { return Err(denied()); }
    }
    let current = child(&child(&open_root()?, "shadercache", false)?, &id, false)?;
    let (pinned, named) = (app.metadata()?, current.metadata()?);
    if (pinned.dev(), pinned.ino()) != (named.dev(), named.ino()) { return Err(denied()); }
    Ok(root.join("shadercache").join(id))
}

#[cfg(not(target_os = "linux"))]
fn prepare_private(_: &Path, _: model::AppId) -> io::Result<PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}

fn private_env(cmd: &mut Command, cache: &Path) {
    // Ordinary play respects inherited overrides. Explicit QA must overwrite
    // the parent AND values already applied to this Command, including aliases.
    cmd.envs(env_vars(cache))
        .env("DXVK_SHADER_CACHE_PATH", cache.join("DXVK_state_cache"))
        .env("VKD3D_SHADER_CACHE_PATH", cache)
        .env("FOSSILIZE_DUMP_PATH", cache.join("fossilize"))
        .env_remove("FOSSILIZE_DUMP_PATH_OVERRIDE")
        .env_remove("MESA_DISK_CACHE_READ_ONLY_FOZ_DBS")
        .env_remove("MESA_DISK_CACHE_READ_ONLY_FOZ_DBS_DYNAMIC_LIST")
        .env_remove("VKD3D_SHADER_CACHE_PATH_READ_ONLY");
}

/// Point a game at its shader cache. Callers must propagate errors before
/// starting the command. Ordinary play retains the player's overrides.
pub fn apply_env(cmd: &mut Command, install_dir: &Path, app_id: model::AppId) -> io::Result<()> {
    apply_for_root(cmd, install_dir, app_id, play_root(app_id))
}

fn apply_for_root(cmd: &mut Command, install_dir: &Path, app_id: model::AppId, root: io::Result<Option<PathBuf>>) -> io::Result<()> {
    if let Some(root) = root? {
        private_env(cmd, &prepare_private(&root, app_id)?);
        return Ok(());
    }
    let Some(cache) = library_cache_dir(install_dir, app_id) else { return Ok(()) };
    // The NVIDIA driver only writes into folders that exist.
    let _ = std::fs::create_dir_all(cache.join("nvidiav1"));
    let _ = std::fs::create_dir_all(cache.join("DXVK_state_cache"));
    if ARM_HOST {
        cmd.envs(arm_env(&cache));
        return Ok(());
    }
    for (k, v) in env_vars(&cache) {
        if std::env::var_os(k).is_none() {
            cmd.env(k, v);
        }
    }
    Ok(())
}

/// A plan pins the database set, tool and observed stamp. Only clones of this
/// plan's token address its worker; a fresh probe has a fresh identity.
pub struct Pending {
    app_id: model::AppId,
    cache: PathBuf,
    dbs: Vec<PathBuf>,
    tool: PathBuf,
    stamp: String,
    cancel: ShaderCancel,
}

#[derive(Clone, Debug)]
pub struct ShaderCancel(std::sync::Arc<Ticket>);

#[derive(Debug, Default)]
struct Ticket {
    flags: std::sync::atomic::AtomicU8,
    // The session must retain this token while blocked. On an unconfirmed
    // wait the original process handle is retained, not just its numeric PID.
    held: std::sync::Mutex<Option<std::process::Child>>,
}

const CLAIMED: u8 = 1;
const SKIP: u8 = 2;
const CLOSED: u8 = 4;

impl ShaderCancel {
    fn new() -> Self {
        Self(std::sync::Arc::new(Ticket::default()))
    }

    /// True only for the first accepted request, never proof that a child exited.
    pub fn request_skip(&self) -> bool {
        self.0.flags.fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| {
            (s & (CLOSED | SKIP) == 0).then_some(s | SKIP)
        }).is_ok()
    }

    /// Recheck only the quarantined child, without re-signalling a numeric PID.
    /// False means there was no such handle. True attests exit, not compilation.
    pub fn retry_reap(&self) -> io::Result<bool> {
        let mut slot = self.0.held.lock().unwrap_or_else(|p| p.into_inner());
        let Some(child) = slot.as_mut() else { return Ok(false) };
        reap_child(child)?;
        slot.take();
        Ok(true)
    }

    fn hold(&self, child: std::process::Child) {
        *self.0.held.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);
    }

    fn claim(&self, owner: &Self) -> Result<(), String> {
        if !std::sync::Arc::ptr_eq(&self.0, &owner.0) {
            return Err("shader worker ticket does not match the plan".into());
        }
        self.0.flags.fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| {
            (s & (CLAIMED | CLOSED) == 0).then_some(s | CLAIMED)
        }).map(|_| ()).map_err(|_| "shader worker ticket already claimed".into())
    }

    fn requested(&self) -> bool { self.0.flags.load(Ordering::Acquire) & SKIP != 0 }
    fn close(&self) -> bool { self.0.flags.fetch_or(CLOSED, Ordering::AcqRel) & SKIP != 0 }
}

impl Pending {
    pub fn cancel_token(&self) -> ShaderCancel { self.cancel.clone() }
}

pub enum PendingState {
    Disabled,
    PrivateScope,
    NoDatabase,
    AlreadyCompiled,
    /// Legacy negative cache: preserve the optional fallback, not "compiled".
    PreviouslyDegraded,
    ToolUnavailable,
    Ready(Pending),
}

/// Missing top-level database directory is normal. Broken entries, I/O
/// errors and inaccessible nested directories are not an empty library.
fn databases(dir: &Path, top: bool, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(dir) {
        Err(e) if top && e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    if !meta.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid shader database directory"));
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let path = entry.path();
        if ty.is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "aliased shader database entry"));
        }
        if ty.is_dir() {
            databases(&path, false, out)?;
        } else {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if ty.is_file() && name.ends_with(".foz") && !name.starts_with("replay_cache")
                && !name.contains("whitelist") && entry.metadata()?.len() > 0 {
                out.push(path);
            }
        }
    }
    Ok(())
}


/// What the compiled cache depends on: the databases, the driver and
/// Valve's replayer. A change in any of them means compiling again.
fn stamp(dbs: &[PathBuf], replayer: &Path, cache: &Path) -> io::Result<String> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in dbs.iter().map(PathBuf::as_path).chain([replayer]) {
        let m = std::fs::metadata(p)?;
        // Same encoding as the pre-W16 successful metadata probe.
        p.hash(&mut h);
        Some((m.len(), Some(m.modified()?))).hash(&mut h);
    }
    driver()?.hash(&mut h);
    if ARM_HOST {
        for key in env_vars(cache).into_iter().map(|(k, _)| k).chain([
            "MESA_SHADER_CACHE_DISABLE", "MESA_GLSL_CACHE_DISABLE", "DXVK_STATE_CACHE",
        ]) {
            if let Some(value) = std::env::var_os(key) {
                (key, value).hash(&mut h);
            }
        }
    }
    Ok(format!("{:016x}", h.finish()))
}

/// A missing optional directory is not a failed read of a present driver.
/// Include the manifest itself (soname-only drivers need not be absolute).
fn driver() -> io::Result<String> {
    match std::fs::read_to_string("/sys/module/nvidia/version") {
        Ok(v) if !v.trim().is_empty() => return Ok(format!("nvidia {}", v.trim())),
        Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "empty driver version")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut icds = Vec::new();
    let mut identified = false;
    for dir in ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"] {
        let entries = match std::fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") { continue; }
            let manifest = std::fs::read(&path)?;
            let doc: serde_json::Value = serde_json::from_slice(&manifest)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid driver manifest"))?;
            let lib = doc.pointer("/ICD/library_path").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing driver library path"))?;
            let m = std::fs::metadata(&path)?;
            let lib_meta = if lib.contains('/') {
                let library = Path::new(dir).join(lib);
                match std::fs::metadata(library) {
                    Ok(m) if m.is_file() => Some((m.len(), m.modified()?)),
                    Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid driver library")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e),
                }
            } else {
                // bare soname: fingerprint the resolved library, not just the manifest.
                let mut dirs: Vec<_> = std::env::var_os("LD_LIBRARY_PATH").iter()
                    .flat_map(std::env::split_paths).filter(|p| p.is_absolute()).collect();
                let triple = if ARM_HOST { "aarch64-linux-gnu" } else if cfg!(target_arch = "x86_64") { "x86_64-linux-gnu" } else { "" };
                for base in ["/usr/lib", "/lib", "/usr/lib64", "/lib64", "/usr/local/lib"] {
                    if !triple.is_empty() { dirs.push(Path::new(base).join(triple)); }
                    dirs.push(PathBuf::from(base));
                }
                let mut found = None;
                for folder in dirs {
                    match std::fs::metadata(folder.join(lib)) {
                        Ok(m) if m.is_file() => { found = Some((m.len(), m.modified()?)); break; }
                        Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid driver library")),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    }
                }
                found
            };
            identified |= lib_meta.is_some();
            // Keep valid legacy stamps when discovery and library identity are
            // unchanged. Unlike before, partial/missing manifests are tracked.
            if let Some((len, modified)) = lib_meta.as_ref().filter(|_| Path::new(lib).is_absolute()) {
                icds.push(format!("{lib}:{len}:{:?}", Some(modified)));
            } else {
                icds.push(format!("{}:{}:{:?}:{lib}:{lib_meta:?}", path.display(), m.len(), m.modified()?));
            }
        }
    }
    if !identified { return Err(io::Error::new(io::ErrorKind::NotFound, "no driver identity available")); }
    icds.sort();
    Ok(icds.join(";"))
}


fn done_file(app_id: model::AppId) -> PathBuf {
    crate::store::config_dir().join("shaders").join(format!("{app_id}.done"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn arm64_replayer(header: &[u8], mode: u32) -> bool {
    // Check the host tool, not the game's architecture. This does not
    // certify dependencies or Vulkan support.
    mode & 0o111 != 0
        && header.len() >= 64
        && &header[..7] == b"\x7fELF\x02\x01\x01"
        && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        && header[18..20] == 183u16.to_le_bytes()
        && header[24..32] != [0; 8]
        && header[52..54] == 64u16.to_le_bytes()
}

#[cfg(target_os = "linux")]
fn replay_root_checked() -> io::Result<Option<PathBuf>> {
    // Match local::find_steam_root's existing order, without projecting an
    // inaccessible steamapps directory to "no optional native tool".
    if let Some(root) = std::env::var_os("STEAM_ROOT") { return Ok(Some(root.into())); }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Ok(None) };
    for name in [".local/share/Steam", ".steam/steam", "Library/Application Support/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
        let root = home.join(name);
        match std::fs::metadata(root.join("steamapps")) {
            Ok(m) if m.is_dir() => return Ok(Some(root)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

#[cfg(not(target_os = "linux"))]
fn replay_root_checked() -> io::Result<Option<PathBuf>> { Ok(local::find_steam_root()) }

fn replayer_checked() -> io::Result<Option<PathBuf>> {
    let runtime = if ARM_HOST { "steamrtarm64" } else { "ubuntu12_64" };
    let Some(root) = replay_root_checked()? else { return Ok(None) };
    let path = root.join(runtime).join("fossilize_replay");
    let m = match std::fs::metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !m.is_file() { return Ok(None); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o111 == 0 { return Ok(None); }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        if !path.is_absolute() { return Ok(None); }
        let mut file = std::fs::File::open(&path)?;
        let mode = file.metadata()?.permissions().mode();
        let mut header = [0; 64];
        match file.read_exact(&mut header) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            other => other?,
        }
        if !arm64_replayer(&header, mode) { return Ok(None); }
    }
    Ok(Some(path))
}


// No replay in explicit QA: the private tree has no downloaded FOZs. Never
// scan the real library, run a host replayer, or read/write a shared .done.
fn ordinary_replay(root: io::Result<Option<PathBuf>>) -> io::Result<()> {
    match root? {
        None => Ok(()),
        Some(_) => Err(io::Error::new(io::ErrorKind::PermissionDenied, "shader replay disabled for private QA")),
    }
}

/// Optional choices are explicit. An error is never evidence of no shader work.
/// This read-only probe may recursively traverse a slow library. Odin calls it
/// from a blocking preparation worker, not from its cancellable session actor.
pub fn pending_checked(install_dir: &Path, app_id: model::AppId) -> io::Result<PendingState> {
    if !precompile() { return Ok(PendingState::Disabled); }
    if play_root(app_id)?.is_some() { return Ok(PendingState::PrivateScope); }
    let cache = library_cache_dir(install_dir, app_id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid shader library path"))?;
    probe(app_id, &cache, || done_file(app_id), replayer_checked, stamp)
}

fn probe(
    app_id: model::AppId,
    cache: &Path,
    done: impl FnOnce() -> PathBuf,
    lookup: impl FnOnce() -> io::Result<Option<PathBuf>>,
    fingerprint: impl FnOnce(&[PathBuf], &Path, &Path) -> io::Result<String>,
) -> io::Result<PendingState> {
    let mut dbs = Vec::new();
    databases(&cache.join("fozpipelinesv6"), true, &mut dbs)?;
    if dbs.is_empty() { return Ok(PendingState::NoDatabase); }
    let Some(tool) = lookup()? else { return Ok(PendingState::ToolUnavailable); };
    dbs.sort();
    let stamp = fingerprint(&dbs, &tool, cache)?;
    match std::fs::read_to_string(done()) {
        Ok(s) if s.trim() == stamp => return Ok(PendingState::AlreadyCompiled),
        Ok(s) if s.trim().strip_prefix("degraded:") == Some(stamp.as_str()) => return Ok(PendingState::PreviouslyDegraded),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(PendingState::Ready(Pending {
        app_id, cache: cache.to_owned(), dbs, tool, stamp, cancel: ShaderCancel::new(),
    }))
}

/// Legacy callers need a job only. Scoped launch consumes the checked result.
pub fn pending(install_dir: &Path, app_id: model::AppId) -> Option<Pending> {
    match pending_checked(install_dir, app_id) {
        Ok(PendingState::Ready(p)) => Some(p),
        Err(e) => { tracing::warn!("shader probe for {app_id}: {e}"); None }
        _ => None,
    }
}


/// `Overall 1234 / 5678` from Fossilize's progress report.
fn overall(line: &str) -> Option<(u32, u32)> {
    let (prefix, rest) = line.trim_start().split_once("Overall ")?;
    if !prefix.is_empty() && !prefix.ends_with(char::is_whitespace) { return None; }
    let (done, total) = rest.split_once('/')?;
    // Newer helpers append a percentage or other detail after the total.
    // Start at the count; never scan ahead for a number in an unrelated suffix.
    let total = total.trim_start();
    let digits = total.bytes().take_while(u8::is_ascii_digit).count();
    let (done, total) = (done.trim().parse().ok()?, total[..digits].parse().ok()?);
    (total > 0 && done <= total).then_some((done, total))
}

// Fossilize redraws its status on CR and uses LF for normal log lines.
const MAX_PROGRESS_RECORD: usize = 4096;

fn read_fossilize_progress(mut reader: impl BufRead, mut emit: impl FnMut((u32, u32))) -> io::Result<()> {
    let mut record = Vec::with_capacity(MAX_PROGRESS_RECORD);
    let mut oversized = false;
    loop {
        let bytes = match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let eof = bytes.is_empty();
        let n = bytes.iter().position(|&b| b == b'\r' || b == b'\n').unwrap_or(bytes.len());
        let terminated = n < bytes.len();
        if !oversized {
            if n > MAX_PROGRESS_RECORD - record.len() {
                // Drop the entire record, not just its prefix. A fragment of
                // an oversized diagnostic must never become a progress report.
                oversized = true;
            } else {
                record.extend_from_slice(&bytes[..n]);
            }
        }
        if terminated || eof {
            if !oversized && !record.is_empty() {
                if let Some(sample) = std::str::from_utf8(&record).ok().and_then(overall) {
                    emit(sample);
                }
            }
            record.clear();
            oversized = false;
        }
        if eof { return Ok(()); }
        reader.consume(n + usize::from(terminated));
    }
}

// A replay worker owns one fresh sample stream. "Overall" is accounting
// from a live helper, not the result of reaping it and verifying its stamp.
#[derive(Default)]
struct ReplayProgress {
    observed: Option<(u32, u32)>,
    visible: (u32, u32),
}

impl ReplayProgress {
    fn observe(&mut self, done: u32, total: u32) -> Option<(u32, u32)> {
        if total == 0 || done > total
            || self.observed.is_some_and(|(prior_done, prior_total)| done < prior_done || total < prior_total)
        {
            return None;
        }
        self.observed = Some((done, total));
        // The existing percentage reader uses f32. Even a non-equal pair
        // can round to 100 there. Keep the established indeterminate
        // readout until genuine worker completion, never pad either count.
        let visible = if (done as f32 / total as f32) * 100.0 >= 100.0 {
            (0, 0)
        } else {
            (done, total)
        };
        (self.visible != visible).then(|| {
            self.visible = visible;
            visible
        })
    }
}

// Shared by one reader and its matching worker. The producer validates every
// complete record in order; only the latest truthful visible value is kept.
// A full pipe must not leave the UI showing the oldest 32 reports indefinitely.
#[derive(Default)]
struct ReplayMailbox {
    state: std::sync::Mutex<ReplayMailboxState>,
}

#[derive(Default)]
struct ReplayMailboxState {
    progress: ReplayProgress,
    delivered: (u32, u32),
}

impl ReplayMailbox {
    fn submit(&self, (done, total): (u32, u32)) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let _ = state.progress.observe(done, total);
    }

    fn emit(&self, event: &mut impl FnMut(CompileEvent)) {
        let next = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let visible = state.progress.visible;
            (visible != state.delivered).then(|| {
                state.delivered = visible;
                visible
            })
        };
        // The actor callback may itself request Skip. Never hold the reader lock.
        if let Some((done, total)) = next {
            event(CompileEvent::Progress { done, total });
        }
    }
}


#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn selected_shader_stage(
    state: &crate::State, scope: &crate::LaunchScope, selected: &Path, canonical: &Path,
) -> Option<crate::LaunchPreparationStage> {
    use crate::LaunchPreparationStage::*;
    let receipt = state.launch_preparation_for(scope.app_id, selected)?;
    if !receipt.ticket.scope.same_turn(scope) || receipt.ticket.canonical_copy != canonical {
        return None;
    }
    match receipt.stage {
        stage @ (ShaderCompiling { .. } | ShaderSkipRequested | ShaderReaping
            | ShaderReapFailed | ShaderReaped | ShaderCompiled | ShaderSkipped
            | ShaderDegraded | ShaderStorageFull | ShaderInputsChanged | ShaderNotStarted) => Some(stage),
        _ => None,
    }
}

/// Presentation-only identity of the copy already chosen by an offline Play.
/// It is deliberately not a LaunchCopyTicket, cannot be submitted/retried,
/// and contains no skip capability. Capture only after the original checked
/// selection; no synchronous filesystem work from the progress painter.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub struct OfflineShaderDisplayCopy {
    owner: model::SteamId,
    epoch: u64,
    app: model::AppId,
    after_turn: u64,
    selected: PathBuf,
    canonical: PathBuf,
    volume: local::odin_storage::LibraryId,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl OfflineShaderDisplayCopy {
    pub fn capture(
        state: &crate::State, game: &model::InstalledGame,
        volume: local::odin_storage::LibraryId,
    ) -> Option<Self> {
        if state.phase != crate::state::Phase::LoggedIn || state.account.is_empty()
            || state.account == "demo" || !matches!(state.link, crate::Link::Offline)
            || state.steam_id == 0 || state.launch_epoch == 0 || state.launching.is_some()
            || state.playing.is_some() || game.app_id == 0
            || game.state != model::InstallState::Installed
            || volume.root() != game.library.as_path() || !volume.can_restore()
        {
            return None;
        }
        let folder = game.install_dir.file_name()?.to_str().filter(|s| local::is_valid_folder_name(s))?;
        if game.install_dir != volume.root().join("steamapps/common").join(folder) {
            return None;
        }
        let owner = state.steam_id;
        let epoch = state.launch_epoch;
        let after_turn = state.launch_scope.filter(|s| s.owner == owner && s.login_epoch == epoch)
            .map_or(0, |s| s.turn);
        Some(Self {
            owner, epoch, app: game.app_id, after_turn,
            selected: game.install_dir.clone(),
            canonical: volume.canonical_root().join("steamapps/common").join(folder),
            volume,
        })
    }

    fn same_context(&self, state: &crate::State, scope: &crate::LaunchScope) -> bool {
        state.phase == crate::state::Phase::LoggedIn
            && !state.account.is_empty() && state.account != "demo"
            && state.steam_id == self.owner && state.launch_epoch == self.epoch
            && scope.owner == self.owner && scope.login_epoch == self.epoch
            && scope.app_id == self.app && scope.turn > self.after_turn
            && state.matches_launch_receipt(scope)
    }

    /// Only the post-State applied Begun belonging to the original offline
    /// request may bind the display's popup instance. No new authorization.
    pub fn admits_begun(&self, state: &crate::State, scope: &crate::LaunchScope) -> bool {
        self.same_context(state, scope)
            && scope.phase == crate::LaunchPhase::Prepare
            && state.matches_applied_launch_outcome(scope, &crate::LaunchOutcome::Begun)
    }

    fn read(
        &self, state: &crate::State, scope: &crate::LaunchScope,
        rows: &[model::InstalledGame], complete: bool,
        current: Option<&local::odin_storage::LibraryId>,
    ) -> Option<crate::LaunchPreparationStage> {
        if !self.same_context(state, scope) || !complete
            || state.launch_outcome.as_ref().is_none_or(crate::LaunchOutcome::terminal)
            || current.is_none_or(|v| self.volume.check(self.volume.root(), v).is_err())
        {
            return None;
        }
        let mut matching = rows.iter().filter(|row| row.app_id == self.app);
        let row = matching.next()?;
        if matching.next().is_some() || row.state != model::InstallState::Installed
            || row.library.as_path() != self.volume.root() || row.install_dir != self.selected
        {
            return None;
        }
        // launch_preparation_for also accepts a canonical alias. The offline
        // display requires BOTH actual original selected path and canonical
        // identity, and only the current worker's state-applied receipt.
        let receipt = state.launch_preparation_for(self.app, &self.selected)?;
        if receipt.selected_dir != self.selected { return None; }
        selected_shader_stage(state, scope, &self.selected, &self.canonical)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn read_current(
        &self, state: &crate::State, scope: &crate::LaunchScope, local: &local::LocalState,
    ) -> Option<crate::LaunchPreparationStage> {
        let current = local::odin_storage::scanned_library(self.volume.root()).ok()?;
        self.read(state, scope, &local.installations, local.incomplete_scans.is_empty(), Some(&current))
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl crate::LaunchCopyTicket {
    /// Read only the exact actor-admitted copy's shader stage, without
    /// exposing a path, transferring the worker's skip ticket, or doing I/O.
    pub fn read_shader_preparation(
        &self, state: &crate::State, scope: &crate::LaunchScope,
    ) -> Option<crate::LaunchPreparationStage> {
        if !self.shader_admission_is_current(state, scope) { return None; }
        selected_shader_stage(state, scope, &self.game.install_dir, &self.canonical)
    }

    /// Copy the actor-published skip capability; never synthesize it from UI
    /// progress, an offline display copy, or another selected path alias.
    pub fn read_shader_skip_ticket(
        &self, state: &crate::State, scope: &crate::LaunchScope,
    ) -> Option<crate::ShaderPreparationTicket> {
        if !self.shader_admission_is_current(state, scope) { return None; }
        let receipt = state.launch_preparation_for(scope.app_id, &self.game.install_dir)?;
        if !matches!(receipt.stage, crate::LaunchPreparationStage::ShaderCompiling { .. })
            || !receipt.ticket.scope.same_turn(scope)
            || receipt.selected_dir != self.game.install_dir
            || receipt.ticket.canonical_copy != self.canonical
        {
            return None;
        }
        receipt.skip.as_ref().filter(|ticket| *ticket == &receipt.ticket).cloned()
    }

    fn shader_admission_is_current(&self, state: &crate::State, scope: &crate::LaunchScope) -> bool {
        self.matches_context(state.steam_id, state.launch_epoch) && self.app_id() == scope.app_id
            && state.matches_launch_receipt(scope)
            && state.launch_copy_receipt.as_ref().is_some_and(|accepted| {
                accepted.ticket.same_attempt(self)
                    && matches!(accepted.status, crate::LaunchCopyStatus::Accepted(turn) if turn.same_turn(scope))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileEvent {
    Progress { done: u32, total: u32 },
    SkipRequested,
    Reaping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileEnd {
    /// Successful exit, unchanged inputs, and persisted + read-back stamp.
    Compiled,
    NotStarted,
    /// A skip was requested and the exact spawned worker was reaped.
    Cancelled,
    OptionalUnavailable,
    StorageFull,
    InputsChanged,
    Degraded,
    /// Not a launch release. Keep the owning session ticket on hold.
    ReapFailed(String),
}

trait Worker {
    fn progress(&mut self, event: &mut impl FnMut(CompileEvent));
    fn poll(&mut self) -> io::Result<Option<bool>>;
    fn stop(&mut self);
    fn reap(&mut self) -> io::Result<()>;
}

struct ReplayWorker {
    child: std::process::Child,
    updates: std::sync::Arc<ReplayMailbox>,
}

impl Worker for ReplayWorker {
    fn progress(&mut self, event: &mut impl FnMut(CompileEvent)) {
        // At most one callback per live poll; terminal checks still win.
        self.updates.emit(event);
    }

    fn poll(&mut self) -> io::Result<Option<bool>> {
        self.child.try_wait().map(|status| status.map(|s| s.success()))
    }

    fn stop(&mut self) {
        // Only the process group created below. Sending a signal is not a wait.
        crate::launch::kill_tree(self.child.id());
    }

    fn reap(&mut self) -> io::Result<()> {
        reap_child(&mut self.child)
    }
}

fn reap_child(child: &mut std::process::Child) -> io::Result<()> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) if replay_group_gone(child.id())? => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::Interrupted => return Err(e),
            _ => {}
        }
        if std::time::Instant::now() >= end {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "shader worker/group exit not confirmed"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn replay_group_gone(pid: u32) -> io::Result<bool> {
    let pgid = libc::pid_t::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid shader process group"))?;
    if pgid <= 1 { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid shader process group")); }
    // SAFETY: signal zero queries existence; it does not signal any process.
    if unsafe { libc::kill(-pgid, 0) } == 0 { return Ok(false); }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::ESRCH) { Ok(true) } else { Err(e) }
}

#[cfg(not(unix))]
fn replay_group_gone(_: u32) -> io::Result<bool> { Ok(true) }

/// A successfully reaped child may still have failed the optional replay.
/// No "compiled" outcome exists here: only the caller can attest the stamp.
enum Observed {
    Success,
    Terminal(CompileEnd),
}

fn stopped(
    w: &mut impl Worker, event: &mut impl FnMut(CompileEvent), signal: bool,
    after_reap: Result<CompileEnd, String>,
) -> Result<CompileEnd, String> {
    event(CompileEvent::Reaping);
    if signal { w.stop(); }
    match w.reap() {
        Ok(()) => after_reap,
        Err(e) => Ok(CompileEnd::ReapFailed(e.to_string())),
    }
}

fn monitor(
    w: &mut impl Worker, requested: impl Fn() -> bool, event: &mut impl FnMut(CompileEvent),
) -> Result<Observed, String> {
    loop {
        if requested() {
            event(CompileEvent::SkipRequested);
            return stopped(w, event, true, Ok(CompileEnd::Cancelled)).map(Observed::Terminal);
        }
        match w.poll() {
            Ok(Some(ok)) => {
                // try_wait reaps the leader. Check for a lingering helper too;
                // never send a signal to a numeric PID after it was reaped.
                // Retire the compiling/Skip UI while group exit is checked.
                event(CompileEvent::Reaping);
                if let Err(e) = w.reap() {
                    return Ok(Observed::Terminal(CompileEnd::ReapFailed(e.to_string())));
                }
                return Ok(if ok { Observed::Success } else { Observed::Terminal(CompileEnd::Degraded) });
            }
            Ok(None) => {
                // A queued line must not outrank an already observed stop or
                // terminal. Terminal/reap/stamp authority stays unchanged.
                w.progress(&mut |sample| { if !requested() { event(sample); } });
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return stopped(w, event, false, Err(format!("shader worker status unavailable: {e}")))
                .map(Observed::Terminal),
        }
    }
}

// Only these scoped checks can supply a reason to the session actor. Neither
// worker text nor an unrelated read/InvalidData error establishes the cause.
#[derive(Debug, Clone, Copy)]
enum VerifiedReplayIssue { StorageFull, InputsChanged }
impl std::fmt::Display for VerifiedReplayIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::StorageFull => "shader cache storage limit",
            Self::InputsChanged => "shader inputs or verification changed" })
    }
}
impl std::error::Error for VerifiedReplayIssue {}

fn write_error(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded =>
            io::Error::new(e.kind(), VerifiedReplayIssue::StorageFull),
        _ => e,
    }
}

fn inputs_changed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, VerifiedReplayIssue::InputsChanged)
}

fn checked_failure(e: io::Error) -> Result<CompileEnd, String> {
    match e.get_ref().and_then(|source| source.downcast_ref::<VerifiedReplayIssue>()) {
        Some(VerifiedReplayIssue::StorageFull) => Ok(CompileEnd::StorageFull),
        Some(VerifiedReplayIssue::InputsChanged) => Ok(CompileEnd::InputsChanged),
        None => Err(e.to_string()),
    }
}

fn checked_inputs(p: &Pending, tool: &Path) -> io::Result<()> {
    checked_inputs_with(p, tool, stamp)
}

fn checked_inputs_with(p: &Pending, tool: &Path,
    read_stamp: impl FnOnce(&[PathBuf], &Path, &Path) -> io::Result<String>) -> io::Result<()> {
    let mut dbs = Vec::new();
    databases(&p.cache.join("fozpipelinesv6"), true, &mut dbs)?;
    dbs.sort();
    if tool != p.tool || dbs != p.dbs || read_stamp(&dbs, tool, &p.cache)? != p.stamp {
        return Err(inputs_changed());
    }
    Ok(())
}

fn verify_written(done: &Path, expected: &str) -> io::Result<()> {
    if std::fs::read_to_string(done)? != expected {
        return Err(inputs_changed());
    }
    Ok(())
}

fn persist_success(done: &Path, value: &str) -> io::Result<()> {
    use std::io::Write;
    let dir = done.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid shader stamp path"))?;
    std::fs::create_dir_all(dir).map_err(write_error)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(write_error)?;
    tmp.write_all(value.as_bytes()).map_err(write_error)?;
    tmp.as_file().sync_all().map_err(write_error)?;
    tmp.persist(done).map_err(|e| write_error(e.error))?;
    verify_written(done, value)
}

struct FinishToken<'a>(&'a ShaderCancel);
impl Drop for FinishToken<'_> {
    fn drop(&mut self) { self.0.close(); }
}

/// Reports events and the terminal state of this particular worker. In
/// particular, ReapFailed must not release the launch ticket.
pub fn compile_checked(
    p: &Pending, token: &ShaderCancel, event: impl FnMut(CompileEvent),
) -> Result<CompileEnd, String> {
    compile_inner(p, token, || false, event)
}

fn before_spawn(skip: bool, enabled: bool, event: &mut impl FnMut(CompileEvent)) -> Option<CompileEnd> {
    if skip { event(CompileEvent::SkipRequested); }
    (skip || !enabled).then_some(CompileEnd::NotStarted)
}

fn compile_inner(
    p: &Pending, token: &ShaderCancel, old_cancel: impl Fn() -> bool, mut event: impl FnMut(CompileEvent),
) -> Result<CompileEnd, String> {
    token.claim(&p.cancel)?;
    let _finish = FinishToken(token);
    let requested = || token.requested() || old_cancel();
    ordinary_replay(play_root(p.app_id)).map_err(|e| e.to_string())?;
    if let Some(outcome) = before_spawn(requested(), precompile(), &mut event) { return Ok(outcome); }
    let Some(tool) = replayer_checked().map_err(|e| e.to_string())? else {
        return Ok(CompileEnd::OptionalUnavailable);
    };
    if let Err(e) = checked_inputs(p, &tool) { return checked_failure(e); }
    ordinary_replay(play_root(p.app_id)).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::create_dir_all(p.cache.join("nvidiav1")) {
        return checked_failure(write_error(e));
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(1).max(1));
    let mut cmd = Command::new(&tool);
    cmd.arg("--progress").arg("--num-threads").arg(threads.to_string()).args(&p.dbs);
    cmd.envs(if ARM_HOST { arm_env(&p.cache) } else { env_vars(&p.cache) });
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    ordinary_replay(play_root(p.app_id)).map_err(|e| e.to_string())?;
    if let Some(outcome) = before_spawn(requested(), precompile(), &mut event) { return Ok(outcome); }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(CompileEnd::OptionalUnavailable),
        Err(e) => return Err(format!("couldn't start fossilize_replay: {e}")),
    };
    let stderr = child.stderr.take();
    let updates = std::sync::Arc::new(ReplayMailbox::default());
    let tx = updates.clone();
    let mut worker = ReplayWorker { child, updates };
    let observed = (|| -> Result<Observed, String> {
        let Some(stderr) = stderr else {
            return stopped(&mut worker, &mut event, true, Err("shader progress pipe unavailable".into())).map(Observed::Terminal);
        };
        if let Err(e) = std::thread::Builder::new().name("shader-progress".into()).spawn(move || {
            // Advisory only: a broken progress pipe cannot authorize completion.
            let _ = read_fossilize_progress(BufReader::new(stderr), |sample| tx.submit(sample));
        }) {
            return stopped(&mut worker, &mut event, true, Err(format!("shader progress reader unavailable: {e}"))).map(Observed::Terminal);
        }
        monitor(&mut worker, requested, &mut event)
    })()?;
    if matches!(&observed, Observed::Terminal(CompileEnd::ReapFailed(_))) { token.hold(worker.child); }
    // Arbitrate a concurrent Skip at the completion boundary before any write.
    let late_skip = token.close() || old_cancel();
    settle(observed, late_skip, &mut event, || {
        ordinary_replay(play_root(p.app_id))?;
        let selected = replayer_checked()?.ok_or_else(inputs_changed)?;
        checked_inputs(p, &selected)?;
        persist_success(&done_file(p.app_id), &p.stamp)
    })
}

fn settle(
    observed: Observed, late_skip: bool, event: &mut impl FnMut(CompileEvent),
    commit: impl FnOnce() -> io::Result<()>,
) -> Result<CompileEnd, String> {
    match observed {
        Observed::Terminal(CompileEnd::ReapFailed(why)) => Ok(CompileEnd::ReapFailed(why)),
        Observed::Terminal(CompileEnd::Cancelled) => Ok(CompileEnd::Cancelled),
        _ if late_skip => { event(CompileEvent::SkipRequested); Ok(CompileEnd::Cancelled) }
        Observed::Terminal(outcome) => Ok(outcome),
        Observed::Success => match commit() {
            Ok(()) => Ok(CompileEnd::Compiled),
            Err(e) => checked_failure(e),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileOutcome { Compiled, Skipped, Degraded }

pub fn compile(p: &Pending, cancel: &AtomicBool, progress: impl FnMut(u32, u32)) -> Result<(), String> {
    match compile_outcome(p, cancel, progress)? {
        CompileOutcome::Compiled => Ok(()),
        CompileOutcome::Skipped => Err("shader replay skipped; not compiled".into()),
        CompileOutcome::Degraded => Err("optional shader replay unavailable or incomplete".into()),
    }
}

pub fn compile_outcome(p: &Pending, cancel: &AtomicBool, mut progress: impl FnMut(u32, u32)) -> Result<CompileOutcome, String> {
    match compile_inner(p, &p.cancel, || cancel.load(Ordering::Acquire), |event| {
        if let CompileEvent::Progress { done, total } = event { progress(done, total); }
    })? {
        CompileEnd::Compiled => Ok(CompileOutcome::Compiled),
        CompileEnd::NotStarted | CompileEnd::Cancelled => Ok(CompileOutcome::Skipped),
        CompileEnd::OptionalUnavailable | CompileEnd::Degraded | CompileEnd::StorageFull | CompileEnd::InputsChanged => Ok(CompileOutcome::Degraded),
        CompileEnd::ReapFailed(reason) => Err(format!("shader worker exit not confirmed: {reason}")),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    // Only disposable files and scripted workers, never the system shader
    // directory, a host replay binary, process signalling or a GPU.
    fn fixture(cache: &Path, done: &Path, tool: bool) -> io::Result<PendingState> {
        probe(42, cache, || done.to_owned(), || Ok(tool.then(|| cache.join("mock-tool"))),
            |_, _, _| Ok("current".into()))
    }

    #[test]
    fn w11_shader_completion_and_degradation_have_distinct_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let dbs = tmp.path().join("fozpipelinesv6");
        std::fs::create_dir(&dbs).unwrap();
        std::fs::write(dbs.join("one.foz"), b"fixture").unwrap();
        let done = tmp.path().join("42.done");
        std::fs::write(&done, "degraded:current").unwrap();
        assert!(matches!(fixture(tmp.path(), &done, true), Ok(PendingState::PreviouslyDegraded)));
        persist_success(&done, "current").unwrap();
        assert!(matches!(fixture(tmp.path(), &done, true), Ok(PendingState::AlreadyCompiled)));
        assert_ne!(CompileOutcome::Skipped, CompileOutcome::Compiled);
    }

    #[test]
    fn w16_shader_absent_tool_stale_and_current_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        let done = cache.join("42.done");
        assert!(matches!(fixture(cache, &done, false), Ok(PendingState::NoDatabase)));
        let dbs = cache.join("fozpipelinesv6");
        std::fs::create_dir_all(dbs.join("inner")).unwrap();
        for f in ["replay_cache1.foz", "xwhitelistx.foz", "other.txt"] {
            std::fs::write(dbs.join(f), b"ignored").unwrap();
        }
        std::fs::write(dbs.join("empty.foz"), b"").unwrap();
        assert!(matches!(fixture(cache, &done, true), Ok(PendingState::NoDatabase)));
        std::fs::write(dbs.join("inner/pipelines.foz"), b"fixture").unwrap();
        assert!(matches!(fixture(cache, &done, false), Ok(PendingState::ToolUnavailable)));
        for prior in ["stale", "degraded:stale"] {
            std::fs::write(&done, prior).unwrap();
            let PendingState::Ready(p) = fixture(cache, &done, true).unwrap() else { panic!("stale stamp hid work") };
            assert_eq!(p.dbs.as_slice(), &[dbs.join("inner/pipelines.foz")]);
            assert_eq!(std::fs::read_to_string(&done).unwrap(), prior);
        }
    }

    #[test]
    fn m29h_shader_probe_normal_absence_and_already_compiled_are_read_only() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        let done = cache.join("42.done");
        assert!(matches!(fixture(cache, &done, false), Ok(PendingState::NoDatabase)));
        assert!(!done.exists());
        let dbs = cache.join("fozpipelinesv6");
        std::fs::create_dir(&dbs).unwrap();
        let db = dbs.join("fixture.foz");
        std::fs::write(&db, b"synthetic").unwrap();
        std::fs::write(&done, "current").unwrap();
        assert!(matches!(fixture(cache, &done, true), Ok(PendingState::AlreadyCompiled)));
        assert_eq!(std::fs::read(&db).unwrap().as_slice(), b"synthetic");
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "current");
    }

    #[test]
    fn w16_shader_read_and_metadata_errors_are_not_absence() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("bad");
        std::fs::create_dir(&bad).unwrap();
        std::fs::write(bad.join("fozpipelinesv6"), b"not a directory").unwrap();
        let done = tmp.path().join("42.done");
        assert!(fixture(&bad, &done, true).is_err());
        let dbs = tmp.path().join("fozpipelinesv6");
        std::fs::create_dir(&dbs).unwrap();
        std::fs::write(dbs.join("x.foz"), b"x").unwrap();
        let cache = tmp.path();
        assert!(probe(42, cache, || done.clone(), || Err(denied()), |_,_,_| panic!("unexpected hash")).is_err());
        assert!(probe(42, cache, || done.clone(), || Ok(Some("mock".into())), |_,_,_| Err(denied())).is_err());
        std::fs::write(&done, [0xff]).unwrap();
        assert!(fixture(cache, &done, true).is_err());
    }

    #[test]
    fn w16_shader_skip_binds_one_worker_and_is_one_shot() {
        let first = ShaderCancel::new();
        let later = ShaderCancel::new();
        assert!(first.claim(&later).is_err());
        assert!(first.clone().request_skip());
        assert!(!later.requested());
        assert!(first.claim(&first).is_ok());
        assert!(first.claim(&first).is_err());
        let mut events = Vec::new();
        assert_eq!(before_spawn(first.requested(), true, &mut |e| events.push(e)), Some(CompileEnd::NotStarted));
        assert_eq!(events, [CompileEvent::SkipRequested]);
        assert_eq!(before_spawn(false, false, &mut |_| panic!()), Some(CompileEnd::NotStarted));
        assert!(first.close());
        assert!(!first.request_skip());
        assert!(!later.retry_reap().unwrap());
        later.close();
        assert!(!later.request_skip());
    }

    #[derive(Default)]
    struct MockWorker {
        fail_poll: bool, fail_wait: bool, ok_exit: bool,
        killed: usize, waits: usize,
    }

    impl Worker for MockWorker {
        fn progress(&mut self, _: &mut impl FnMut(CompileEvent)) {}
        fn poll(&mut self) -> io::Result<Option<bool>> {
            if self.fail_poll { Err(io::Error::other("poll fixture")) } else { Ok(Some(self.ok_exit)) }
        }
        fn stop(&mut self) { self.killed += 1; }
        fn reap(&mut self) -> io::Result<()> {
            self.waits += 1;
            if self.fail_wait { Err(io::Error::other("wait fixture")) } else { Ok(()) }
        }
    }

    #[test]
    fn w16_shader_skip_kill_is_not_wait_proof() {
        for fail_wait in [false, true] {
            let mut w = MockWorker { fail_wait, ..Default::default() };
            let mut events = Vec::new();
            let observed = monitor(&mut w, || true, &mut |e| events.push(e)).unwrap();
            assert_eq!((w.killed, w.waits), (1, 1));
            assert_eq!(events, [CompileEvent::SkipRequested, CompileEvent::Reaping]);
            let out = settle(observed, true, &mut |_| panic!(), || panic!("cancel wrote stamp")).unwrap();
            if fail_wait { assert!(matches!(out, CompileEnd::ReapFailed(_))); }
            else { assert_eq!(out, CompileEnd::Cancelled); }
        }
    }

    #[test]
    fn w16_shader_poll_and_wait_errors_do_not_release_the_ticket() {
        let mut w = MockWorker { fail_poll: true, fail_wait: true, ..Default::default() };
        let observed = monitor(&mut w, || false, &mut |_| {}).unwrap();
        assert!(matches!(settle(observed, false, &mut |_| {}, || panic!()), Ok(CompileEnd::ReapFailed(_))));
        assert_eq!((w.killed, w.waits), (0, 1));
        w.fail_wait = false;
        assert!(monitor(&mut w, || false, &mut |_| {}).is_err());
    }

    #[test]
    fn shader_changed_inventory_is_not_worker_text() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("synthetic-tool");
        let p = Pending { app_id: 42, cache: dir.path().to_owned(), dbs: vec![],
            tool: tool.clone(), stamp: "before".into(), cancel: ShaderCancel::new() };
        assert_eq!(checked_failure(checked_inputs_with(&p, &dir.path().join("other"),
            |_,_,_| panic!()).unwrap_err()).unwrap(), CompileEnd::InputsChanged);
        assert_eq!(checked_failure(checked_inputs_with(&p, &tool,
            |_,_,_| Ok("after".into())).unwrap_err()).unwrap(), CompileEnd::InputsChanged);
        assert!(checked_inputs_with(&p, &tool, |_,_,_| Ok("before".into())).is_ok());
        let db = dir.path().join("fozpipelinesv6");
        std::fs::create_dir(&db).unwrap();
        std::fs::write(db.join("test.foz"), b"synthetic").unwrap();
        assert_eq!(checked_failure(checked_inputs_with(&p, &tool,
            |_,_,_| panic!()).unwrap_err()).unwrap(), CompileEnd::InputsChanged);
    }

    #[test]
    fn shader_verified_failure_is_scoped_to_its_operation() {
        for k in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
            let failed = settle(Observed::Success, false, &mut |_| panic!(),
                || Err(write_error(io::Error::new(k, "private worker text"))));
            assert_eq!(failed.unwrap(), CompileEnd::StorageFull);
            assert!(checked_failure(io::Error::from(k)).is_err()); // not a verified write
        }
        assert!(checked_failure(io::Error::new(io::ErrorKind::InvalidData,
            "shader inputs changed since probe")).is_err());
        assert_eq!(settle(Observed::Terminal(CompileEnd::ReapFailed("held".into())), true,
            &mut |_| panic!(), || panic!()).unwrap(), CompileEnd::ReapFailed("held".into()));
    }

    #[test]
    fn w16_shader_only_verified_success_publishes_a_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let done = tmp.path().join("42.done");
        std::fs::write(&done, "old").unwrap();
        let mut w = MockWorker::default();
        let failed = monitor(&mut w, || false, &mut |_| {}).unwrap();
        assert_eq!(settle(failed, false, &mut |_| {}, || panic!("failed replay wrote stamp")).unwrap(), CompileEnd::Degraded);
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "old");
        w.ok_exit = true;
        let success = monitor(&mut w, || false, &mut |_| {}).unwrap();
        assert_eq!(settle(success, false, &mut |_| {}, || verify_written(&done, "new")).unwrap(), CompileEnd::InputsChanged);
        assert_eq!(settle(Observed::Success, true, &mut |_| {}, || panic!()).unwrap(), CompileEnd::Cancelled);
        assert_eq!(settle(Observed::Success, false, &mut |_| {}, || persist_success(&done, "new")).unwrap(), CompileEnd::Compiled);
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "new");
        assert!(persist_success(&done.join("not-a-dir"), "bad").is_err());
    }


    #[test]
    fn reads_fossilize_progress() {
        assert_eq!(overall("Fossilize INFO:    Overall 120 / 4096"), Some((120, 4096)));
        assert_eq!(overall("Fossilize INFO:    Compile graphics 186 / 207, skipped 21"), None);
        assert_eq!(overall("Fossilize INFO:    Overall 120 / 4096 (2.9%)"), Some((120, 4096)));
        assert_eq!(overall("Overall 120 / -4096 (2.9%)"), None);
        assert_eq!(overall("Overall 120 / ? (4096)"), None);
        assert_eq!(overall("Overall 1 / 4294967296 (0%)"), None);
    }

    #[test]
    fn w39_shader_worker_rejects_invalid_regressive_and_false_full_readouts() {
        assert_eq!(overall("Fossilize INFO: NotOverall 1 / 2"), None);
        assert_eq!(overall("Fossilize INFO: Overall 1 / 0"), None);
        assert_eq!(overall("Fossilize INFO: Overall 3 / 2"), None);
        let (mut first, mut other) = (ReplayProgress::default(), ReplayProgress::default());
        assert_eq!(first.observe(2, 10), Some((2, 10)));
        assert_eq!(other.observe(1, 4), Some((1, 4)));
        assert_eq!(first.observe(2, 10), None);
        assert_eq!(first.observe(1, 10), None);
        assert_eq!(first.observe(3, 9), None);
        assert_eq!(first.observe(3, 12), Some((3, 12)));
        assert_eq!(first.observe(12, 12), Some((0, 0)));
        assert_eq!(first.observe(11, 12), None);
        assert_eq!(first.observe(12, 20), Some((12, 20)));
        assert_eq!(first.observe(u32::MAX - 1, u32::MAX), Some((0, 0)));
        assert_eq!(other.observe(2, 4), Some((2, 4)));

        let mut state = ReplayProgress::default();
        let mut visible = Vec::new();
        let stream = b"NotOverall 1 / 8\rOverall 1 / 0 (0%)\rOverall 9 / 8 (112%)\r\
                       Overall 4 / 8 (50%)\rOverall 3 / 8 (37%)\rOverall 8 / 8 (100%)\n";
        read_fossilize_progress(&stream[..], |(done, total)| {
            visible.extend(state.observe(done, total));
        }).unwrap();
        assert_eq!(visible, [(4, 8), (0, 0)]);
    }

    #[test]
    fn w53_shader_progress_stream_emits_cr_before_next_read_and_accepts_suffix() {
        use std::cell::Cell;
        use std::io::Read;
        struct Tail<'a>(&'a Cell<bool>, &'a [u8]);
        impl Read for Tail<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                assert!(self.0.get(), "CR report must be visible while the helper is still live");
                self.1.read(dst)
            }
        }
        let seen = Cell::new(false);
        let first = &b"Overall 120 / 4096 (2.9%)\r"[..];
        let tail = Tail(&seen, b"\nOverall 122 / 4096\rOverall 123 / 4096\nOverall 124 / 4096");
        let mut values = Vec::new();
        read_fossilize_progress(BufReader::with_capacity(3, first.chain(tail)), |sample| {
            seen.set(true);
            values.push(sample);
        }).unwrap();
        assert_eq!(values, [(120, 4096), (122, 4096), (123, 4096), (124, 4096)]);
    }

    #[test]
    fn w53_shader_progress_skips_whole_oversized_or_invalid_record_and_recovers() {
        let mut data = b"Overall 1 / 8".to_vec();
        data.resize(MAX_PROGRESS_RECORD, b' '); // the exact limit is valid
        data.extend_from_slice(b"\nOverall 2 / 8 ");
        data.extend(std::iter::repeat(b' ').take(MAX_PROGRESS_RECORD));
        data.extend_from_slice(b"Overall 3 / 8\rOverall 4 / 8 \xff\r\nOverall 5 / 8");
        let mut values = Vec::new();
        read_fossilize_progress(BufReader::with_capacity(17, data.as_slice()), |s| values.push(s)).unwrap();
        assert_eq!(values, [(1, 8), (5, 8)]);
    }

    #[test]
    fn w39_shader_terminal_preempts_queued_progress() {
        struct Queued { progress_calls: usize, stopped: bool }
        impl Worker for Queued {
            fn progress(&mut self, event: &mut impl FnMut(CompileEvent)) {
                self.progress_calls += 1;
                event(CompileEvent::Progress { done: 4, total: 5 });
            }
            fn poll(&mut self) -> io::Result<Option<bool>> { Ok(Some(false)) }
            fn stop(&mut self) { self.stopped = true; }
            fn reap(&mut self) -> io::Result<()> { Ok(()) }
        }
        for skip in [false, true] {
            let mut worker = Queued { progress_calls: 0, stopped: false };
            let mut events = Vec::new();
            let result = monitor(&mut worker, || skip, &mut |e| events.push(e)).unwrap();
            assert_eq!(worker.progress_calls, 0);
            assert_eq!(worker.stopped, skip);
            if skip {
                assert!(matches!(result, Observed::Terminal(CompileEnd::Cancelled)));
                assert_eq!(events, [CompileEvent::SkipRequested, CompileEvent::Reaping]);
            } else {
                assert!(matches!(result, Observed::Terminal(CompileEnd::Degraded)));
                assert_eq!(events, [CompileEvent::Reaping]);
            }
        }
    }

    #[test]
    fn w52_m28o_shader_leader_exit_retires_compiling_before_group_receipt() {
        for (ok_exit, fail_wait) in [(true, false), (false, false), (true, true)] {
            let mut worker = MockWorker { ok_exit, fail_wait, ..Default::default() };
            let mut events = Vec::new();
            let observed = monitor(&mut worker, || false, &mut |e| events.push(e)).unwrap();
            assert_eq!(events, [CompileEvent::Reaping]);
            assert_eq!((worker.killed, worker.waits), (0, 1));
            match (ok_exit, fail_wait) {
                (_, true) => assert!(matches!(observed, Observed::Terminal(CompileEnd::ReapFailed(_)))),
                (true, false) => assert!(matches!(observed, Observed::Success)),
                (false, false) => assert!(matches!(observed, Observed::Terminal(CompileEnd::Degraded))),
            }
        }
    }

    // Replay the actual progress decoder, observer, monitor, and settle
    // path with a deterministic child boundary; never spawn a helper here.
    struct ShaderFeedbackFixture {
        stream: Option<&'static [u8]>,
        readout: ReplayProgress,
        child_ok: bool,
        reap_ok: bool,
        stops: usize,
        reaps: usize,
    }

    impl ShaderFeedbackFixture {
        fn new(stream: &'static [u8], child_ok: bool, reap_ok: bool) -> Self {
            Self {
                stream: Some(stream),
                readout: ReplayProgress::default(),
                child_ok,
                reap_ok,
                stops: 0,
                reaps: 0,
            }
        }
    }

    impl Worker for ShaderFeedbackFixture {
        fn progress(&mut self, event: &mut impl FnMut(CompileEvent)) {
            let input = self.stream.take().expect("one live progress poll");
            read_fossilize_progress(BufReader::with_capacity(3, input), |(done, total)| {
                if let Some((done, total)) = self.readout.observe(done, total) {
                    event(CompileEvent::Progress { done, total });
                }
            })
            .unwrap();
        }

        fn poll(&mut self) -> io::Result<Option<bool>> {
            Ok(self.stream.is_none().then_some(self.child_ok))
        }

        fn stop(&mut self) {
            self.stops += 1;
        }

        fn reap(&mut self) -> io::Result<()> {
            self.reaps += 1;
            if self.reap_ok {
                Ok(())
            } else {
                Err(io::Error::other("child exit not verified"))
            }
        }
    }

    #[test]
    fn w53_m46v_shader_cancel_while_draining_a_live_readout() {
        use std::cell::Cell;
        let bytes = b"Overall 2 / 8\rOverall 2 / 8\rOverall 1 / 8\rOverall 3 / 8\rOverall 8 / 8";
        for reap_ok in [true, false] {
            let mut worker = ShaderFeedbackFixture::new(bytes, true, reap_ok);
            let cancelled = Cell::new(false);
            let mut events = Vec::new();
            let observed = monitor(&mut worker, || cancelled.get(), &mut |event| {
                // User presses Skip after precisely the first visible sample.
                if matches!(event, CompileEvent::Progress { .. }) {
                    cancelled.set(true);
                }
                events.push(event);
            })
            .unwrap();
            assert_eq!((worker.stops, worker.reaps), (1, 1));
            assert_eq!(
                events,
                [
                    CompileEvent::Progress { done: 2, total: 8 },
                    CompileEvent::SkipRequested,
                    CompileEvent::Reaping,
                ]
            );
            let result = settle(
                observed,
                cancelled.get(),
                &mut |_| panic!("duplicate skip notification"),
                || panic!("cancelled or unconfirmed worker must not write a stamp"),
            )
            .unwrap();
            assert_eq!(
                result,
                if reap_ok {
                    CompileEnd::Cancelled
                } else {
                    CompileEnd::ReapFailed("child exit not verified".into())
                }
            );
        }
    }

    #[test]
    fn w53_m46v_shader_empty_or_repeat_readout_retires_before_verification() {
        let sample = CompileEvent::Progress { done: 2, total: 8 };
        let empty = &b"\r\nOverall 0 / 0\rOffline diagnostic: no shader progress\n"[..];
        let repeated = &b"Overall 2 / 8\rOverall 2 / 8\nOverall 1 / 8\rOverall 2 / 8"[..];
        let offline_error = "fixture: inputs could not be read offline";
        for (bytes, detail) in [(empty, None), (repeated, Some(sample))] {
            for mode in 0..6 {
                let mut worker = ShaderFeedbackFixture::new(bytes, mode != 0, true);
                let mut events = Vec::new();
                let observed = monitor(&mut worker, || false, &mut |e| events.push(e)).unwrap();
                assert_eq!((worker.stops, worker.reaps), (0, 1));
                assert_eq!(
                    events,
                    detail.into_iter().chain([CompileEvent::Reaping]).collect::<Vec<_>>()
                );
                let mut writes = 0;
                let result = settle(observed, mode == 5, &mut |e| events.push(e), || {
                    writes += 1;
                    match mode {
                        1 => Ok(()),
                        2 => Err(inputs_changed()),
                        3 => Err(io::Error::new(io::ErrorKind::PermissionDenied, offline_error)),
                        4 => Err(write_error(io::Error::from(io::ErrorKind::StorageFull))),
                        _ => panic!("failed or cancelled replay must not verify/persist"),
                    }
                });
                let expected = match mode {
                    0 => Ok(CompileEnd::Degraded),
                    1 => Ok(CompileEnd::Compiled),
                    2 => Ok(CompileEnd::InputsChanged),
                    3 => Err(offline_error.to_string()),
                    4 => Ok(CompileEnd::StorageFull),
                    5 => Ok(CompileEnd::Cancelled),
                    _ => unreachable!(),
                };
                assert_eq!(result, expected);
                assert_eq!(writes, usize::from((1..=4).contains(&mode)));
                assert_eq!(
                    events.last(),
                    Some(if mode == 5 {
                        &CompileEvent::SkipRequested
                    } else {
                        &CompileEvent::Reaping
                    })
                );
            }
        }
    }

    // Exercise the actual reader/mailbox/monitor with synthetic progress, not
    // the GPU process. A single live poll follows a burst longer than the old
    // bounded FIFO; the user may skip while the helper is otherwise silent.
    struct MailboxFixture {
        mailbox: std::sync::Arc<ReplayMailbox>,
        polls: u32,
        stopped: u32,
        reaped: u32,
        ok_exit: bool,
        fail_reap: bool,
    }

    impl Worker for MailboxFixture {
        fn progress(&mut self, event: &mut impl FnMut(CompileEvent)) {
            self.mailbox.emit(event);
        }
        fn poll(&mut self) -> io::Result<Option<bool>> {
            self.polls += 1;
            Ok((self.polls > 1).then_some(self.ok_exit))
        }
        fn stop(&mut self) { self.stopped += 1; }
        fn reap(&mut self) -> io::Result<()> {
            self.reaped += 1;
            if self.fail_reap { Err(io::Error::other("synthetic unreaped helper")) } else { Ok(()) }
        }
    }

    fn mailbox_lines(mailbox: &ReplayMailbox, n: u32, total: u32) {
        let mut bytes = Vec::new();
        for i in 1..=n {
            use std::io::Write;
            write!(&mut bytes, "Overall {i} / {total}\r").unwrap();
        }
        use std::io::Write;
        write!(&mut bytes, "Overall {} / {total}\rOverall {n} / {}\nOverall 3 / 0\r",
            n - 1, total - 1).unwrap();
        bytes.extend_from_slice(b"Overall 999 / 1\rOverall 5 / 8 \xff\r");
        read_fossilize_progress(BufReader::with_capacity(7, bytes.as_slice()),
            |sample| mailbox.submit(sample)).unwrap();
    }

    #[test]
    fn m54g_progress_burst_keeps_latest_valid_sample_and_truthful_full_boundary() {
        let mailbox = ReplayMailbox::default();
        mailbox_lines(&mailbox, 96, 128);
        let mut events = Vec::new();
        mailbox.emit(&mut |e| events.push(e));
        assert_eq!(events, [CompileEvent::Progress { done: 96, total: 128 }],
            "a live helper may be silent after a burst; its newest valid report is known");
        mailbox.emit(&mut |_| panic!("duplicate tick"));
        mailbox.submit((95, 128));
        mailbox.submit((96, 127));
        mailbox.emit(&mut |_| panic!("regressive report"));
        mailbox.submit((128, 128));
        mailbox.emit(&mut |e| events.push(e));
        assert_eq!(events.last(), Some(&CompileEvent::Progress { done: 0, total: 0 }));
        mailbox.submit((127, 128));
        mailbox.emit(&mut |_| panic!("obsolete near-complete"));
        mailbox.submit((128, 160));
        mailbox.emit(&mut |e| events.push(e));
        assert_eq!(events.last(), Some(&CompileEvent::Progress { done: 128, total: 160 }));
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn m54g_cancel_burst_then_bad_cache_and_fresh_retry_have_separate_witnesses() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        let done = cache.join("42.done");
        let dbs = cache.join("fozpipelinesv6");
        std::fs::create_dir(&dbs).unwrap();
        std::fs::write(dbs.join("synthetic.foz"), b"fixture").unwrap();
        std::fs::write(&done, "stale").unwrap();
        let PendingState::Ready(first) = fixture(cache, &done, true).unwrap() else {
            panic!("stale marker must not be completion");
        };
        let first_token = first.cancel_token();
        first_token.claim(&first.cancel).unwrap();
        let old = std::sync::Arc::new(ReplayMailbox::default());
        mailbox_lines(&old, 65, 100);
        let mut worker = MailboxFixture { mailbox: old.clone(), polls: 0, stopped: 0, reaped: 0, ok_exit: true, fail_reap: false };
        let mut events = Vec::new();
        let observed = monitor(&mut worker, || first_token.requested(), &mut |e| {
            if matches!(e, CompileEvent::Progress { .. }) { assert!(first_token.request_skip()); }
            events.push(e);
        }).unwrap();
        assert_eq!(events, [CompileEvent::Progress { done: 65, total: 100 },
            CompileEvent::SkipRequested, CompileEvent::Reaping]);
        assert_eq!((worker.stopped, worker.reaped), (1, 1));
        assert_eq!(settle(observed, first_token.close(), &mut |_| panic!("extra skip"),
            || panic!("cancel wrote a completion stamp")).unwrap(), CompileEnd::Cancelled);
        assert!(!first_token.request_skip());
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "stale");
        old.submit((99, 100));

        // Only disposable fixture paths are changed. A value at the database
        // directory path is InvalidData, not proof of an empty/compiled cache.
        let bad = cache.join("unreadable-shape");
        std::fs::create_dir(&bad).unwrap();
        std::fs::write(bad.join("fozpipelinesv6"), b"not a directory").unwrap();
        assert!(fixture(&bad, &done, true).is_err());
        let empty = cache.join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(matches!(fixture(&empty, &done, true), Ok(PendingState::NoDatabase)));
        let PendingState::Ready(retry) = fixture(cache, &done, true).unwrap() else {
            panic!("new launch must remain eligible after cancel and probe error");
        };
        let token = retry.cancel_token();
        assert!(token.claim(&first_token).is_err());
        token.claim(&retry.cancel).unwrap();
        assert!(!token.requested());
        let current = std::sync::Arc::new(ReplayMailbox::default());
        current.submit((3, 9));
        let mut worker = MailboxFixture { mailbox: current.clone(), polls: 0, stopped: 0, reaped: 0, ok_exit: true, fail_reap: false };
        let mut events = Vec::new();
        let observed = monitor(&mut worker, || token.requested(), &mut |e| events.push(e)).unwrap();
        assert_eq!(events, [CompileEvent::Progress { done: 3, total: 9 }, CompileEvent::Reaping]);
        assert_eq!((worker.stopped, worker.reaped), (0, 1));
        assert!(!token.close());
        assert_eq!(settle(observed, false, &mut |_| panic!("unexpected skip"),
            || persist_success(&done, &retry.stamp)).unwrap(), CompileEnd::Compiled);
        assert!(matches!(fixture(cache, &done, true), Ok(PendingState::AlreadyCompiled)));
    }

    #[test]
    fn m54g_queued_progress_never_preempts_terminal_or_failed_reap() {
        for (skip, fail_reap) in [(false,false),(true,false),(false,true),(true,true)] {
            let mailbox = std::sync::Arc::new(ReplayMailbox::default());
            mailbox_lines(&mailbox, 72, 90);
            let mut worker = MailboxFixture { mailbox, polls: 1, stopped: 0, reaped: 0, ok_exit: false, fail_reap };
            let mut events = Vec::new();
            let observed = monitor(&mut worker, || skip, &mut |e| events.push(e)).unwrap();
            assert_eq!(worker.stopped, u32::from(skip));
            assert_eq!(worker.reaped, 1);
            assert_eq!(events, if skip { vec![CompileEvent::SkipRequested, CompileEvent::Reaping] }
                else { vec![CompileEvent::Reaping] });
            assert_eq!(settle(observed, skip, &mut |_| panic!("unexpected skip"),
                || panic!("terminal must never write a stamp")).unwrap(),
                if fail_reap { CompileEnd::ReapFailed("synthetic unreaped helper".into()) }
                else if skip { CompileEnd::Cancelled } else { CompileEnd::Degraded });
        }
    }


    #[test]
    fn w39_shader_readout_is_exact_copy_and_current_worker() {
        use crate::{Event, LaunchOutcome, LaunchPhase, LaunchPreparationReceipt,
            LaunchPreparationStage as Stage, LaunchScope, Link, ShaderPreparationTicket};
        let mut state = crate::State::default();
        let scope = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: 4, phase: LaunchPhase::Spawn };
        let a = PathBuf::from("/fixture/a");
        let b = PathBuf::from("/fixture/b");
        for event in [
            Event::LoggedIn { steam_id: 7, account: "fixture".into() },
            Event::Link(Link::Online),
            Event::LaunchEpoch { owner: 7, epoch: 2 },
            Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun },
        ] { state.apply(&event); }
        let ticket = ShaderPreparationTicket { scope, worker: 1, connection: 3, canonical_copy: a.clone() };
        let active = LaunchPreparationReceipt {
            ticket, selected_dir: a.clone(), sequence: 2,
            stage: Stage::ShaderCompiling { done: 2, total: 6 }, skip: None,
        };
        state.apply(&Event::LaunchPreparation(active.clone()));
        assert_eq!(selected_shader_stage(&state, &scope, &a, &a), Some(active.stage));
        assert_eq!(selected_shader_stage(&state, &scope, &b, &b), None);
        assert_eq!(selected_shader_stage(&state, &scope, &a, &b), None);
        assert_eq!(selected_shader_stage(&state, &LaunchScope { app_id: 43, ..scope }, &a, &a), None);
        state.apply(&Event::LaunchPreparation(LaunchPreparationReceipt {
            sequence: 3, stage: Stage::ShaderSkipped, ..active.clone()
        }));
        state.apply(&Event::LaunchPreparation(active.clone()));
        assert_eq!(selected_shader_stage(&state, &scope, &a, &a), Some(Stage::ShaderSkipped));
        for (i, reason) in [Stage::ShaderStorageFull, Stage::ShaderInputsChanged].into_iter().enumerate() {
            state.apply(&Event::LaunchPreparation(LaunchPreparationReceipt {
                sequence: 4 + i as u64, stage: reason, ..active.clone()
            }));
            assert_eq!(selected_shader_stage(&state, &scope, &a, &a), Some(reason));
            assert_eq!(selected_shader_stage(&state, &scope, &b, &b), None);
            for foreign in [LaunchScope { owner: scope.owner + 1, ..scope },
                LaunchScope { login_epoch: scope.login_epoch + 1, ..scope },
                LaunchScope { turn: scope.turn + 1, ..scope }] {
                assert_eq!(selected_shader_stage(&state, &foreign, &a, &a), None);
            }
            assert!(state.launch_preparation_for(scope.app_id, &a).unwrap().skip.is_none());
        }
        let retry = LaunchScope { turn: 5, ..scope };
        state.apply(&Event::LaunchScoped { scope: retry, outcome: LaunchOutcome::Begun });
        state.apply(&Event::LaunchPreparation(active));
        assert_eq!(selected_shader_stage(&state, &retry, &a, &a), None);
    }

    #[test]
    fn w52_offline_shader_display_requires_applied_turn_copy_volume_and_live_worker() {
        use crate::{Event, LaunchOutcome as O, LaunchPhase, LaunchPreparationReceipt,
            LaunchPreparationStage as Stage, LaunchScope, Link, ShaderPreparationTicket};
        let volume = |mount| -> local::odin_storage::LibraryId {
            serde_json::from_value(serde_json::json!({
                "root":"/fixture/B", "canonical":"/fixture/B", "boot":"fixture",
                "mount":mount, "unique_mount":mount, "mount_point":"/fixture/B",
                "device":1, "root_inode":2, "apps_inode":3, "apps_device":1
            })).unwrap()
        };
        let game = model::InstalledGame {
            app_id: 42, name: "Same name".into(), library: "/fixture/B".into(),
            install_dir: "/fixture/B/steamapps/common/Play".into(),
            state: model::InstallState::Installed, size_on_disk: 0, last_updated: None,
            last_update_bytes: None, last_played: None, playtime_minutes: None,
        };
        let mut other = game.clone();
        other.library = "/fixture/A".into();
        other.install_dir = "/fixture/A/steamapps/common/Play".into();
        let rows = [game.clone()];
        let mut state = crate::State::default();
        for event in [
            Event::LoggedIn { steam_id: 7, account: "fixture".into() },
            Event::Link(Link::Offline),
            Event::LaunchEpoch { owner: 7, epoch: 2 },
        ] { state.apply(&event); }
        let begun = LaunchScope { owner: 7, login_epoch: 2, app_id: 42,
            turn: 5, phase: LaunchPhase::Prepare };
        let old = LaunchScope { turn: 4, ..begun };
        state.apply(&Event::LaunchScoped { scope: old, outcome: O::Begun });
        state.apply(&Event::LaunchScoped { scope: old, outcome: O::Cancelled });
        state.launching = None;
        let original_volume = volume(11);
        let anchor = OfflineShaderDisplayCopy::capture(&state, &game, original_volume.clone()).unwrap();
        assert!(!anchor.admits_begun(&state, &old));
        assert!(!anchor.admits_begun(&state, &begun)); // not applied
        state.apply(&Event::LaunchScoped { scope: begun, outcome: O::Begun });
        assert!(anchor.admits_begun(&state, &begun));
        let scope = LaunchScope { phase: LaunchPhase::Spawn, ..begun };
        assert_eq!(anchor.read(&state, &scope, &rows, true, Some(&original_volume)), None);
        let ticket = ShaderPreparationTicket { scope, worker: 2, connection: 3,
            canonical_copy: game.install_dir.clone() };
        let pending = LaunchPreparationReceipt { ticket, selected_dir: game.install_dir.clone(), sequence: 1,
            stage: Stage::ShaderCompiling { done: 0, total: 0 }, skip: None };
        state.apply(&Event::LaunchPreparation(pending.clone()));
        let current = state.launch_scope.unwrap();
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&original_volume)), Some(pending.stage));
        let active = LaunchPreparationReceipt { sequence: 2,
            stage: Stage::ShaderCompiling { done: 2, total: 6 }, ..pending.clone() };
        state.apply(&Event::LaunchPreparation(active.clone()));
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&original_volume)), Some(active.stage));
        assert_eq!(anchor.read(&state, &current, &[other.clone()], true, Some(&original_volume)), None);
        assert_eq!(anchor.read(&state, &current, &[game.clone(), other.clone()], true, Some(&original_volume)), None);
        assert_eq!(anchor.read(&state, &current, &rows, false, Some(&original_volume)), None);
        assert_eq!(anchor.read(&state, &current, &rows, true, None), None);
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&volume(12))), None);
        // A different selected path cannot use the original canonical alias.
        let wrong = LaunchPreparationReceipt {
            selected_dir: other.install_dir.clone(), sequence: 3, ..active.clone()
        };
        state.apply(&Event::LaunchPreparation(wrong));
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&original_volume)), None);
        let next = LaunchPreparationReceipt { sequence: 4, ..active.clone() };
        state.apply(&Event::LaunchPreparation(next.clone()));
        state.apply(&Event::LaunchPreparation(pending));
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&original_volume)), Some(next.stage));
        let mut stale_worker = active.clone();
        stale_worker.ticket.worker = 1;
        stale_worker.sequence = 9;
        state.apply(&Event::LaunchPreparation(stale_worker));
        assert_eq!(anchor.read(&state, &current, &rows, true, Some(&original_volume)), Some(next.stage));
        let failed = LaunchPreparationReceipt { sequence: 5, stage: Stage::ShaderReapFailed, ..next };
        state.apply(&Event::LaunchPreparation(failed));
        state.apply(&Event::LaunchScoped { scope, outcome: O::Failed("The shader worker has not exited.".into()) });
        assert_eq!(anchor.read(&state, &scope, &rows, true, Some(&original_volume)), None);
        let later = LaunchScope { turn: 6, ..begun };
        state.apply(&Event::LaunchScoped { scope: later, outcome: O::Begun });
        state.apply(&Event::LaunchPreparation(active));
        assert_eq!(anchor.read(&state, &scope, &rows, true, Some(&original_volume)), None);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        assert_eq!(anchor.read(&state, &later, &rows, true, Some(&original_volume)), None);
    }
    #[test]
    fn shader_cache_requires_the_library_and_app() {
        let game = Path::new("/other/SteamApps/common/Game");
        assert_eq!(arm_cache_dir(game, 42).unwrap(), Path::new("/other/SteamApps/shadercache/42"));
        assert_ne!(arm_cache_dir(game, 42), arm_cache_dir(game, 43));
        assert_ne!(arm_cache_dir(game, 42), arm_cache_dir(Path::new("/lib/steamapps/common/Game"), 42));
        assert_eq!(arm_cache_dir(game, 0), None);
        for bad in [
            "relative/steamapps/common/Game", "/tmp/common/Game", "/lib/steamapps/downloading/Game",
            "/lib/steamapps/common", "/lib/steamapps/common/Game/bin", "/lib/../steamapps/common/Game",
        ] {
            assert_eq!(arm_cache_dir(Path::new(bad), 42), None, "{bad}");
        }
    }

    #[test]
    fn arm_cache_preserves_inherited_directories_for_game_and_replay() {
        let cache = Path::new("/other/steamapps/shadercache/42");
        assert_eq!(arm_defaults(cache, |_| false), env_vars(cache));
        for alias in ["MESA_SHADER_CACHE_DIR", "MESA_GLSL_CACHE_DIR"] {
            let vars = arm_defaults(cache, |k| k == alias || k == "MESA_DISK_CACHE_SINGLE_FILE");
            assert!(!vars.iter().any(|(k, _)| matches!(*k,
                "MESA_SHADER_CACHE_DIR" | "MESA_GLSL_CACHE_DIR" | "MESA_DISK_CACHE_SINGLE_FILE")));
            assert!(vars.iter().any(|(k, _)| *k == "DXVK_STATE_CACHE_PATH"));
        }
        assert!(arm_defaults(cache, |_| true).is_empty());
    }

    #[test]
    fn shader_replay_requires_a_native_arm64_header() {
        let mut hdr = [0; 64];
        hdr[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        hdr[16] = 3;
        hdr[18] = 183;
        hdr[25] = 1;
        hdr[52] = 64;
        assert!(arm64_replayer(&hdr, 0o755));
        hdr[16] = 2;
        assert!(arm64_replayer(&hdr, 0o500));
        assert!(!arm64_replayer(&hdr[..63], 0o755));
        assert!(!arm64_replayer(&hdr, 0o644));
        for (offset, value) in [(0, 0), (4, 1), (5, 2), (6, 0), (16, 1), (18, 62), (18, 3), (25, 0), (52, 0)] {
            let mut bad = hdr;
            bad[offset] = value;
            assert!(!arm64_replayer(&bad, 0o755), "offset {offset}");
        }
    }

    #[test]
    fn private_selection_never_downgrades_an_invalid_scope_to_the_library() {
        let root = || PathBuf::from("/tmp/generation");
        assert!(checked_root(false, Ok(None), 42).unwrap().is_none());
        assert_eq!(checked_root(true, Ok(Some(root())), 42).unwrap(), Some(root()));
        assert!(checked_root(true, Ok(None), 42).is_err());
        assert!(checked_root(false, Ok(Some(root())), 42).is_err());
        assert!(checked_root(true, Ok(Some(root())), 0).is_err());
        assert!(checked_root(true, Err(denied()), 42).is_err());
        for bad in ["relative", "/", "/proc/self/fd/7", "/tmp/a/../b"] {
            assert!(checked_root(true, Ok(Some(bad.into())), 42).is_err());
        }
        assert!(ordinary_replay(Ok(None)).is_ok());
        assert!(ordinary_replay(Ok(Some(root()))).is_err());
        assert!(ordinary_replay(Err(denied())).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_cache_replaces_overrides_and_does_not_touch_the_library() {
        use std::os::unix::fs::{DirBuilderExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let dir = |path: &Path| std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        let root = tmp.path().join("private");
        let apps = tmp.path().join("real/steamapps");
        let game = apps.join("common/Game");
        std::fs::create_dir_all(&game).unwrap();
        dir(&root);
        let mut cmd = Command::new("not-executed");
        // Missing pre-created shadercache, failed provider, symlinked shadercache.
        assert!(apply_for_root(&mut cmd, &game, 42, Ok(Some(root.clone()))).is_err());
        assert!(apply_for_root(&mut cmd, &game, 42, Err(denied())).is_err());
        symlink(&apps, root.join("shadercache")).unwrap();
        assert!(apply_for_root(&mut cmd, &game, 42, Ok(Some(root.clone()))).is_err());
        assert!(!apps.join("42").exists());
        assert!(!apps.join("shadercache").exists());

        let clean = tmp.path().join("clean");
        dir(&clean);
        dir(&clean.join("shadercache"));
        let cache = clean.join("shadercache/42");
        let mut cmd = Command::new("not-executed");
        for key in ["STEAM_COMPAT_SHADER_PATH", "__GL_SHADER_DISK_CACHE_PATH", "MESA_SHADER_CACHE_DIR",
            "MESA_GLSL_CACHE_DIR", "DXVK_STATE_CACHE_PATH", "DXVK_SHADER_CACHE_PATH",
            "VKD3D_SHADER_CACHE_PATH", "FOSSILIZE_DUMP_PATH", "FOSSILIZE_DUMP_PATH_OVERRIDE"] {
            cmd.env(key, &apps);
        }
        apply_for_root(&mut cmd, &game, 42, Ok(Some(clean.clone()))).unwrap();
        let get = |key: &str| cmd.get_envs().find(|(k, _)| *k == key).and_then(|(_, v)| v);
        for (key, wanted) in [
            ("STEAM_COMPAT_SHADER_PATH", cache.clone()), ("MESA_SHADER_CACHE_DIR", cache.clone()),
            ("MESA_GLSL_CACHE_DIR", cache.clone()), ("VKD3D_SHADER_CACHE_PATH", cache.clone()),
            ("__GL_SHADER_DISK_CACHE_PATH", cache.join("nvidiav1")),
            ("DXVK_STATE_CACHE_PATH", cache.join("DXVK_state_cache")),
            ("DXVK_SHADER_CACHE_PATH", cache.join("DXVK_state_cache")),
            ("FOSSILIZE_DUMP_PATH", cache.join("fossilize")),
        ] {
            assert_eq!(get(key), Some(wanted.as_os_str()), "{key}");
        }
        assert!(get("FOSSILIZE_DUMP_PATH_OVERRIDE").is_none());
        assert!(cache.join("nvidiav1").is_dir());
        assert!(cache.join("DXVK_state_cache").is_dir());
        // Reuse for plan assembly only while the private cache is still fresh.
        assert!(prepare_private(&clean, 42).is_ok());
        symlink(&apps, cache.join("DXVK_state_cache/alias")).unwrap();
        assert!(prepare_private(&clean, 42).is_err());
        assert!(!apps.join("shadercache").exists());
    }

    #[test]
    fn finds_the_cache_beside_the_library() {
        let d = cache_dir(Path::new("/lib/steamapps/common/Game"), 42).unwrap();
        assert_eq!(d, Path::new("/lib/steamapps/shadercache/42"));
    }
}
