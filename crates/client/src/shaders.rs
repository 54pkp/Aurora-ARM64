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

/// Shaders a game has that weren't compiled yet for this GPU driver.
pub struct Pending {
    app_id: model::AppId,
    cache: PathBuf,
    dbs: Vec<PathBuf>,
    stamp: String,
}

/// The pipeline databases to replay: all of `fozpipelinesv6/`, except
/// Fossilize's own bookkeeping (replay caches, whitelists).
fn databases(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            databases(&p, out);
        } else if name.ends_with(".foz") && !name.starts_with("replay_cache") && !name.contains("whitelist") && e.metadata().is_ok_and(|m| m.len() > 0) {
            out.push(p);
        }
    }
}

/// What the compiled cache depends on: the databases, the driver and
/// Valve's replayer. A change in any of them means compiling again.
fn stamp(dbs: &[PathBuf], replayer: &Path, cache: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let meta = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    for p in dbs.iter().map(PathBuf::as_path).chain([replayer]) {
        p.hash(&mut h);
        meta(p).hash(&mut h);
    }
    driver().hash(&mut h);
    if ARM_HOST {
        // A previous replay into a different cache cannot satisfy this launch.
        for key in env_vars(cache).into_iter().map(|(k, _)| k).chain([
            "MESA_SHADER_CACHE_DISABLE", "MESA_GLSL_CACHE_DISABLE", "DXVK_STATE_CACHE",
        ]) {
            if let Some(value) = std::env::var_os(key) {
                (key, value).hash(&mut h);
            }
        }
    }
    format!("{:016x}", h.finish())
}

/// The GPU driver in use: NVIDIA's module version, else the Vulkan drivers
/// installed (Mesa updates change their files).
fn driver() -> String {
    if let Ok(v) = std::fs::read_to_string("/sys/module/nvidia/version") {
        return format!("nvidia {}", v.trim());
    }
    let mut icds: Vec<String> = ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter_map(|e| {
            let lib = std::fs::read_to_string(e.path()).ok()?;
            let lib = lib.split("\"library_path\"").nth(1)?.split('"').nth(1)?.to_string();
            let m = std::fs::metadata(&lib).ok()?;
            Some(format!("{lib}:{}:{:?}", m.len(), m.modified().ok()))
        })
        .collect();
    icds.sort();
    icds.join(";")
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

fn replayer() -> Option<PathBuf> {
    let runtime = if ARM_HOST { "steamrtarm64" } else { "ubuntu12_64" };
    let path = local::find_steam_root()?.join(runtime).join("fossilize_replay");
    if !path.is_file() {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        if !path.is_absolute() {
            return None;
        }
        let mut file = std::fs::File::open(&path).ok()?;
        let mode = file.metadata().ok()?.permissions().mode();
        let mut header = [0; 64];
        file.read_exact(&mut header).ok()?;
        if !arm64_replayer(&header, mode) {
            return None;
        }
    }
    Some(path)
}

// No replay in explicit QA: the private tree has no downloaded FOZs. Never
// scan the real library, run a host replayer, or read/write a shared .done.
fn ordinary_replay(root: io::Result<Option<PathBuf>>) -> io::Result<()> {
    match root? {
        None => Ok(()),
        Some(_) => Err(io::Error::new(io::ErrorKind::PermissionDenied, "shader replay disabled for private QA")),
    }
}

/// The game's shaders, if there are some to compile before it starts.
pub fn pending(install_dir: &Path, app_id: model::AppId) -> Option<Pending> {
    if !precompile() || ordinary_replay(play_root(app_id)).is_err() {
        return None;
    }
    let cache = library_cache_dir(install_dir, app_id)?;
    // On ARM64 missing native tools are common. Avoid scanning the library
    // in that case. Other hosts keep their original lazy tool lookup.
    let tool = if ARM_HOST { Some(replayer()?) } else { None };
    let mut dbs = Vec::new();
    databases(&cache.join("fozpipelinesv6"), &mut dbs);
    if dbs.is_empty() {
        return None;
    }
    dbs.sort();
    let stamp = stamp(&dbs, &tool.or_else(replayer)?, &cache);
    if std::fs::read_to_string(done_file(app_id)).is_ok_and(|s| {
        let value = s.trim();
        value == stamp || value.strip_prefix("degraded:") == Some(stamp.as_str())
    }) {
        return None;
    }
    Some(Pending { app_id, cache, dbs, stamp })
}

/// `Overall 1234 / 5678` from Fossilize's progress report.
fn overall(line: &str) -> Option<(u32, u32)> {
    let rest = line.split("Overall").nth(1)?;
    let (done, total) = rest.split_once('/')?;
    Some((done.trim().parse().ok()?, total.trim().parse().ok()?))
}

/// Compile the shaders, reporting `(done, total)` as it goes. Stops early
/// (without remembering it as done) when `cancel` is set. Pipelines already
/// in the driver's cache go fast, so a skipped run picks up where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileOutcome {
    Compiled,
    Skipped,
    Degraded,
}

/// Legacy caller compatibility. New scoped launch producers consume
/// compile_outcome, not the historical optional-success projection.
pub fn compile(p: &Pending, cancel: &AtomicBool, progress: impl FnMut(u32, u32)) -> Result<(), String> {
    compile_outcome(p, cancel, progress).map(|_| ())
}

pub fn compile_outcome(p: &Pending, cancel: &AtomicBool, mut progress: impl FnMut(u32, u32)) -> Result<CompileOutcome, String> {
    // Recheck even if a Pending was built before selection of the QA scope.
    ordinary_replay(play_root(p.app_id)).map_err(|e| e.to_string())?;
    // A queued job may have been skipped or disabled before it started.
    if cancel.load(Ordering::Relaxed) || !precompile() {
        return Ok(CompileOutcome::Skipped);
    }
    let replayer = replayer().ok_or(if ARM_HOST {
        "Steam's fossilize_replay is missing or incompatible"
    } else {
        "Steam's fossilize_replay is missing"
    })?;
    let _ = std::fs::create_dir_all(p.cache.join("nvidiav1"));
    // Leave a core for the rest of the desktop.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(1).max(1));
    let mut cmd = Command::new(&replayer);
    cmd.arg("--progress").arg("--num-threads").arg(threads.to_string()).args(&p.dbs);
    let vars = if ARM_HOST {
        arm_env(&p.cache)
    } else {
        env_vars(&p.cache)
    };
    cmd.envs(vars).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    tracing::info!("compiling shaders for {} ({} databases, {threads} threads)", p.app_id, p.dbs.len());
    let mut child = cmd.spawn().map_err(|e| format!("couldn't start fossilize_replay: {e}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().ok_or("no stderr")?;
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(o) = overall(&line) {
                let _ = tx.send(o);
            }
        }
    });
    let status = loop {
        while let Ok((done, total)) = rx.try_recv() {
            progress(done, total);
        }
        if cancel.load(Ordering::Relaxed) {
            crate::launch::kill_tree(child.id());
            let _ = child.wait();
            tracing::info!("shader compile for {} skipped", p.app_id);
            return Ok(CompileOutcome::Skipped);
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    };
    // Even a run that crashed in the driver is remembered: running it again
    // would only crash again. The game compiles what's missing itself.
    let (outcome, marker) = compile_marker(status.success(), &p.stamp);
    if outcome == CompileOutcome::Degraded {
        tracing::warn!("fossilize_replay for {} ended with {status}; game compiles remaining shaders", p.app_id);
    }
    ordinary_replay(play_root(p.app_id)).map_err(|e| e.to_string())?;
    let done = done_file(p.app_id);
    if let Some(dir) = done.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(done, marker).map_err(|e| e.to_string())?;
    Ok(outcome)
}

fn compile_marker(success: bool, stamp: &str) -> (CompileOutcome, String) {
    if success { (CompileOutcome::Compiled, stamp.to_owned()) }
    else { (CompileOutcome::Degraded, format!("degraded:{stamp}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w11_shader_completion_and_degradation_have_distinct_markers() {
        assert_eq!(compile_marker(true, "fixture"), (CompileOutcome::Compiled, "fixture".into()));
        assert_eq!(compile_marker(false, "fixture"), (CompileOutcome::Degraded, "degraded:fixture".into()));
        assert_ne!(CompileOutcome::Skipped, CompileOutcome::Compiled);
    }

    #[test]
    fn reads_fossilize_progress() {
        assert_eq!(overall("Fossilize INFO:    Overall 120 / 4096"), Some((120, 4096)));
        assert_eq!(overall("Fossilize INFO:    Compile graphics 186 / 207, skipped 21"), None);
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
