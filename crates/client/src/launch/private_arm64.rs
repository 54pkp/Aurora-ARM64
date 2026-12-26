//! Private QA Play only. An ARM-looking registration or outer SLR is not
//! proof that the selected Wine payload can run in native ARM64 mode.
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use local::compat::{self, CompatTool};

const DENIED: &str = "Private QA Play cannot verify the selected ARM64 tool and runtime; launch stopped.";
const SLR: u32 = 4185400;
const PRELOADER: &str = "files/lib/wine/aarch64-unix/wine-preloader";
const MAX_INPUT: u64 = 16 * 1024 * 1024;

fn denied() -> String { DENIED.into() }

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    dev: u64,
    ino: u64,
    mount: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    links: u64,
    size: u64,
    ctime: (i64, i64),
    digest: Option<[u8; 32]>,
}

fn mount_id(file: &File) -> Result<u64, String> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(|_| denied())?;
    let mut ids = info.lines().filter_map(|s| s.strip_prefix("mnt_id:"));
    let id = ids.next().and_then(|s| s.trim().parse::<u64>().ok()).filter(|n| *n != 0).ok_or_else(denied)?;
    if ids.next().is_some() { return Err(denied()); }
    Ok(id)
}

fn stamp(path: &Path, file: &File, meta: &Metadata, digest: Option<[u8; 32]>) -> Result<Stamp, String> {
    Ok(Stamp { path: path.to_owned(), dev: meta.dev(), ino: meta.ino(), mount: mount_id(file)?,
        uid: meta.uid(), gid: meta.gid(), mode: meta.mode(), links: meta.nlink(), size: meta.len(),
        ctime: (meta.ctime(), meta.ctime_nsec()), digest })
}

fn verified_fd(path: &Path, directory: bool, executable: bool) -> Result<(File, Metadata), String> {
    if !path.is_absolute() || fs::canonicalize(path).ok().as_deref() != Some(path) { return Err(denied()); }
    // O_PATH first: never open an unknown FIFO, device or linked replacement
    // for reading. Compare the actual FD's path and mount before reading.
    let pin = OpenOptions::new().read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path).map_err(|_| denied())?;
    let m = pin.metadata().map_err(|_| denied())?;
    let fd_path = PathBuf::from(format!("/proc/self/fd/{}", pin.as_raw_fd()));
    if fs::read_link(&fd_path).ok().as_deref() != Some(path)
        || (if directory { !m.is_dir() } else { !m.is_file() })
        || !(m.uid() == 0 || m.uid() == unsafe { libc::geteuid() })
        || m.mode() & 0o022 != 0
        || (executable && (m.mode() & 0o111 == 0 || m.mode() & 0o6000 != 0))
    { return Err(denied()); }
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::fstatvfs(pin.as_raw_fd(), stat.as_mut_ptr()) } != 0 { return Err(denied()); }
    let flags = unsafe { stat.assume_init() }.f_flag;
    if flags & libc::ST_RDONLY == 0 || (executable && flags & libc::ST_NOEXEC != 0) { return Err(denied()); }
    if executable { super::odin_launch::executable_for_user(path).map_err(|_| denied())?; }
    if directory { return Ok((pin, m)); }
    let file = OpenOptions::new().read(true).custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&fd_path).map_err(|_| denied())?;
    let meta = file.metadata().map_err(|_| denied())?;
    if stamp(path, &pin, &m, None)? != stamp(path, &file, &meta, None)? { return Err(denied()); }
    Ok((file, meta))
}

fn pin_dir(path: &Path) -> Result<Stamp, String> {
    let (fd, m) = verified_fd(path, true, false)?;
    stamp(path, &fd, &m, None)
}

fn pin_file(path: &Path, executable: bool) -> Result<(Stamp, Vec<u8>), String> {
    let (mut fd, m) = verified_fd(path, false, executable)?;
    if m.len() == 0 || m.len() > MAX_INPUT { return Err(denied()); }
    let before = stamp(path, &fd, &m, None)?;
    let mut bytes = Vec::new();
    (&mut fd).take(MAX_INPUT + 1).read_to_end(&mut bytes).map_err(|_| denied())?;
    if bytes.len() as u64 != m.len() { return Err(denied()); }
    let after = fd.metadata().map_err(|_| denied())?;
    if before != stamp(path, &fd, &after, None)? { return Err(denied()); }
    let digest = super::sha256_bytes(&bytes);
    let now = verified_fd(path, false, executable)?;
    if before != stamp(path, &now.0, &now.1, None)? { return Err(denied()); }
    Ok((Stamp { digest: Some(digest), ..before }, bytes))
}

fn native_payload(bytes: &[u8]) -> bool {
    // Require a complete, loadable ELF64 little-endian image with an
    // executable PT_LOAD segment, not merely an invented machine header.
    if bytes.len() < 64 || bytes[..7] != *b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([bytes[16], bytes[17]]), 2 | 3)
        || bytes[18..20] != [0xb7, 0] || bytes[20..24] != [1, 0, 0, 0]
        || bytes[52..54] != [64, 0] || bytes[54..56] != [56, 0]
    { return false; }
    let Some(offset) = u64::from_le_bytes(bytes[32..40].try_into().unwrap()).try_into().ok().filter(|n: &usize| *n >= 64) else {
        return false;
    };
    let count = usize::from(u16::from_le_bytes([bytes[56], bytes[57]]));
    let Some(end) = count.checked_mul(56).and_then(|len| offset.checked_add(len)) else { return false; };
    if count == 0 || end > bytes.len() { return false; }
    bytes[offset..end].chunks_exact(56).any(|p| {
        if p[..4] != [1, 0, 0, 0] || p[4] & 1 == 0 { return false; }
        let start = u64::from_le_bytes(p[8..16].try_into().unwrap());
        let file_len = u64::from_le_bytes(p[32..40].try_into().unwrap());
        let mem_len = u64::from_le_bytes(p[40..48].try_into().unwrap());
        file_len != 0 && mem_len >= file_len
            && start.checked_add(file_len).is_some_and(|end| end <= bytes.len() as u64)
    })
}

fn read_vdf_pin(path: &Path) -> Result<(Stamp, vdf::Obj), String> {
    let (pin, bytes) = pin_file(path, false)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| denied())?.trim_start_matches('\u{feff}');
    Ok((pin, vdf::parse(text).map_err(|_| denied())?))
}

fn pin_app_manifest(dir: &Path, app: u32) -> Result<Stamp, String> {
    let common = dir.parent().filter(|p| p.file_name() == Some(OsStr::new("common"))).ok_or_else(denied)?;
    let steamapps = common.parent().filter(|p| p.file_name() == Some(OsStr::new("steamapps"))).ok_or_else(denied)?;
    let (pin, doc) = read_vdf_pin(&steamapps.join(format!("appmanifest_{app}.acf")))?;
    let state = doc.obj("AppState").ok_or_else(denied)?;
    if state.u64("appid") != Some(u64::from(app))
        || state.u64("StateFlags") != Some(4)
        || state.str("installdir").map(OsStr::new) != dir.file_name()
    { return Err(denied()); }
    Ok(pin)
}

fn pin_registration(tool: &CompatTool) -> Result<Stamp, String> {
    if let Some(id) = tool.app_id { return pin_app_manifest(&tool.dir, id); }
    // Match the same registered key and confined install root, not a label
    // or folder-name fallback. Discovery uses up to three ancestors.
    for parent in tool.dir.ancestors().take(3) {
        let path = parent.join("compatibilitytool.vdf");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(denied()),
            Ok(_) => {}
        }
        let (pin, doc) = read_vdf_pin(&path)?;
        let tools = doc.obj("compatibilitytools").and_then(|d| d.obj("compat_tools")).ok_or_else(denied)?;
        let mut matches = tools.iter().filter(|(name, _)| name.eq_ignore_ascii_case(&tool.name));
        let Some((_, value)) = matches.next() else { continue };
        if matches.next().is_some() { return Err(denied()); }
        let entry = value.as_obj().ok_or_else(denied)?;
        let install = match entry.get("install_path") {
            None => parent.to_owned(),
            Some(v) => {
                let rel = Path::new(v.as_str().ok_or_else(denied)?);
                if rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
                    return Err(denied());
                }
                parent.join(rel)
            }
        };
        if fs::canonicalize(install).ok().as_deref() != Some(tool.dir.as_path()) { return Err(denied()); }
        return Ok(pin);
    }
    Err(denied())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    private: PathBuf,
    app: u32,
    steam_root: PathBuf,
    key: String,
    tool: CompatTool,
    script: PathBuf,
    template: Vec<String>,
    runtime: PathBuf,
    install: PathBuf,
    target: PathBuf,
    cwd: PathBuf,
    game_args: Vec<String>,
    input: Vec<Stamp>,
}

// qa_play_root itself is pinned to one process-lifetime scope by store's
// OnceLock. First actual preparation binds its plan; UI previews do not.
// A different selection after the first preparation requires a new scope.
static PREPARED: OnceLock<Binding> = OnceLock::new();

impl Binding {
    pub(super) fn inspect(private: &Path, app: u32, steam_root: &Path, key: &str,
                          tool: &CompatTool, runtime: &Path, install: &Path, target: &Path,
                          cwd: &Path, game_args: &[String]) -> Result<Self, String> {
        if !tool.is_arm64() || tool.runtime_app != Some(SLR)
            || compat::named_tool(steam_root, key).as_ref() != Some(tool)
        { return Err(denied()); }
        let (script, template) = tool.commandline().ok_or_else(denied)?;
        if script != tool.dir.join("proton") { return Err(denied()); }
        let runtime_dir = runtime.parent().ok_or_else(denied)?;
        if runtime.file_name() != Some(OsStr::new("_v2-entry-point"))
            || runtime_dir.file_name() != Some(OsStr::new("SteamLinuxRuntime_4-arm64"))
            || compat::app_dir(steam_root, SLR).as_deref() != Some(runtime_dir)
        { return Err(denied()); }
        let (manifest, doc) = read_vdf_pin(&tool.dir.join("toolmanifest.vdf"))?;
        if doc.obj("manifest").and_then(|d| d.u64("require_tool_appid")) != Some(u64::from(SLR)) { return Err(denied()); }
        let (payload, bytes) = pin_file(&tool.dir.join(PRELOADER), true)?;
        if !native_payload(&bytes) { return Err(denied()); }
        let input = vec![pin_dir(&tool.dir)?, pin_registration(tool)?, manifest,
            pin_file(&script, true)?.0, payload, pin_dir(runtime_dir)?,
            pin_app_manifest(runtime_dir, SLR)?, pin_file(runtime, true)?.0];
        Ok(Self { private: private.to_owned(), app, steam_root: steam_root.to_owned(), key: key.to_owned(),
            tool: tool.clone(), script, template, runtime: runtime.to_owned(),
            install: install.to_owned(), target: target.to_owned(), cwd: cwd.to_owned(), game_args: game_args.to_vec(), input })
    }

    pub(super) fn recheck(&self) -> Result<(), String> {
        if super::odin_launch::private_play_root(self.app)?.as_deref() != Some(self.private.as_path())
            || local::find_steam_root().as_deref() != Some(self.steam_root.as_path())
            || super::app_proton(self.app).as_deref().map(str::trim) != Some(self.key.as_str())
        { return Err(denied()); }
        let now = Self::inspect(&self.private, self.app, &self.steam_root, &self.key, &self.tool, &self.runtime,
            &self.install, &self.target, &self.cwd, &self.game_args)?;
        if now != *self || PREPARED.get().is_some_and(|p| p != self) { return Err(denied()); }
        Ok(())
    }

    pub(super) fn bind(&self) -> Result<(), String> {
        self.recheck()?;
        let current = PREPARED.get_or_init(|| self.clone());
        if current != self { return Err(denied()); }
        Ok(())
    }

    pub(super) fn prepared(private: &Path, app: u32) -> Result<&'static Self, String> {
        let bound = PREPARED.get().filter(|p| p.private == private && p.app == app).ok_or_else(denied)?;
        bound.recheck()?;
        Ok(bound)
    }

    // Verify exact unwrapped command identity. For the existing systemd-run
    // scope, caller supplies the exact expected wrapper built by Aurora, not
    // an argv search that an unrelated wrapper could satisfy.
    pub(super) fn matches_install(&self, install: &Path) -> bool { self.install == install }

    pub(super) fn game_command(&self) -> Command { self.command(self.target.as_os_str(), &self.game_args) }

    pub(super) fn command(&self, program: &OsStr, args: &[String]) -> Command {
        let mut cmd = Command::new(&self.runtime);
        cmd.arg("--verb=waitforexitandrun").arg("--").arg(&self.script)
            .args(super::expand_compat_tool_template_args(&self.template, "waitforexitandrun"))
            .arg(program).args(args);
        cmd
    }
}

pub(super) fn same_command(actual: &Command, expected: &Command) -> bool {
    let args = |c: &Command| c.get_args().map(OsStr::to_owned).collect::<Vec<OsString>>();
    actual.get_program() == expected.get_program() && args(actual) == args(expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w124_private_arm64_requires_real_elf_machine_not_name_or_script() {
        // Only bytes for a pure parser exercise; never create or run an image.
        let mut header = [0u8; 128];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[16] = 3; header[18] = 183; header[20] = 1; header[32] = 64;
        header[52] = 64; header[54] = 56; header[56] = 1;
        header[64] = 1; header[68] = 1; header[72] = 120;
        header[96] = 8; header[104] = 8;
        assert!(native_payload(&header));
        assert!(!native_payload(&[]));
        assert!(!native_payload(&header[..64]));
        assert!(!native_payload(&header[..127]));
        assert!(!native_payload(b"#!/bin/sh\n"));
        assert!(!native_payload(&header[..63]));
        for machine in [3u8, 62] {
            let mut wrong = header; wrong[18] = machine;
            assert!(!native_payload(&wrong));
        }
        let mut wrong = header; wrong[5] = 2;
        assert!(!native_payload(&wrong));
    }

    #[test]
    fn w124_private_arm64_binding_rejects_tool_mount_digest_and_target_drift() {
        let stamp = Stamp { path: "/qa/tool/preloader".into(), dev: 1, ino: 2, mount: 3,
            uid: 1000, gid: 1000, mode: 0o100755, links: 1, size: 128, ctime: (1, 2), digest: Some([4; 32]) };
        let bound = Binding { private: "/qa/private".into(), app: 99, steam_root: "/qa/steam".into(), key: "arm64".into(),
            tool: CompatTool { app_id: None, name: "arm64".into(), display: "ARM64".into(), dir: "/qa/tool".into(), runtime_app: Some(SLR) },
            script: "/qa/tool/proton".into(), template: vec![], runtime: "/qa/slr/_v2-entry-point".into(),
            install: "/qa/game".into(), target: "/qa/game/game.exe".into(), cwd: "/qa/game".into(), game_args: vec![], input: vec![stamp] };
        let mut changed = bound.clone();
        changed.input[0].ino += 1;
        assert_ne!(changed, bound);
        changed = bound.clone(); changed.input[0].mount += 1;
        assert_ne!(changed, bound);
        changed = bound.clone(); changed.input[0].digest = Some([5; 32]);
        assert_ne!(changed, bound);
        changed = bound.clone(); changed.key = "other".into();
        assert_ne!(changed, bound);
        changed = bound.clone(); changed.target = "/qa/game/other.exe".into();
        assert_ne!(changed, bound);
    }

    #[test]
    fn w124_private_arm64_command_identity_is_exact_not_substring() {
        let mut expected = Command::new("/qa/slr/_v2-entry-point");
        expected.args(["--verb=waitforexitandrun", "--", "/qa/selected/proton", "game"]);
        let mut drift = Command::new("/qa/slr/_v2-entry-point");
        drift.args(["--verb=waitforexitandrun", "--", "/qa/other/proton", "game"]);
        assert!(!same_command(&drift, &expected));
        assert!(same_command(&expected, &expected));
        let mut wrapper = Command::new("/other");
        wrapper.args(["/qa/slr/_v2-entry-point", "--", "/qa/selected/proton", "game"]);
        assert!(!same_command(&wrapper, &expected));
    }
}
