//! Read-only Linux `/proc` verification for the K09 local bridge.
//!
//! 0.1.7's loopback backend has no authentication, so the host proves as much
//! as the kernel allows before connecting: exactly one listener on the declared
//! loopback endpoint, one same-user process holding that socket, a plugin
//! process tree rooted at a Loader process whose environment names the
//! verified plugin directory, and a process image that runs the installed
//! backend path. Anything ambiguous or unreadable is rejected.
//!
//! Only the two `DECKY_PLUGIN_*` environment keys are inspected; other values
//! are discarded immediately and nothing is logged. This is best-effort for
//! same-user processes: a malicious same-user process can still race or
//! impersonate the process tree; see the K09 residual-risk report.

use super::declaration::Declaration;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(test)]
pub(super) const TCP_PORT_HEX: &str = "22B7"; // 8887

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BackendIdentity {
    pub pid: u32,
    pub inode: u64,
    // PID reuse or reparenting anywhere up through the trusted loader
    // invalidates the authorization for this particular live connection.
    lineage: Vec<(u32, u64, (u64, u64))>,
}

#[cfg(test)]
impl BackendIdentity {
    pub(super) fn fixture(pid: u32, inode: u64) -> Self {
        Self { pid, inode, lineage: Vec::new() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VerifyError {
    Unreadable,
    NotRunning,
    Ambiguous,
    WrongOwner,
    NotLoaderOwned,
    ContentUnverified,
    Changed,
}

// Only static, source-selected stages may leave this verifier. Never carry
// command lines, paths or environment values into the bridge warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VerifyFailure {
    pub(super) reason: VerifyError,
    pub(super) step: &'static str,
}

impl VerifyError {
    pub(super) fn at(self, step: &'static str) -> VerifyFailure {
        VerifyFailure { reason: self, step }
    }
}

pub(super) struct ProcView {
    root: PathBuf,
    systemd_unit_paths: Vec<PathBuf>,
    #[cfg(test)]
    denied_exe_pids: Vec<u32>,
    // A non-root test runner owns its synthetic installed files. Real procfs
    // always requires uid 0; this override is only set by the fixture ctor.
    #[cfg(test)]
    fixture_root_uid: Option<u32>,
}

impl ProcView {
    pub(super) fn real() -> Self {
        Self {
            root: PathBuf::from("/proc"),
            systemd_unit_paths: vec![
                PathBuf::from("/etc/systemd/system/plugin_loader.service"),
                PathBuf::from("/usr/lib/systemd/system/plugin_loader.service"),
            ],
            #[cfg(test)]
            denied_exe_pids: Vec::new(),
            #[cfg(test)]
            fixture_root_uid: None,
        }
    }

    #[cfg(test)]
    fn at(root: PathBuf) -> Self {
        Self {
            root,
            systemd_unit_paths: Vec::new(),
            denied_exe_pids: Vec::new(),
            fixture_root_uid: Some(euid()),
        }
    }

    fn service_owner(&self) -> u32 {
        #[cfg(test)]
        if let Some(uid) = self.fixture_root_uid {
            return uid;
        }
        0
    }

    fn read(&self, rel: &str) -> io::Result<Vec<u8>> {
        fs::read(self.root.join(rel))
    }

    fn read_string(&self, rel: &str) -> io::Result<String> {
        self.read(rel).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn read_link(&self, rel: &str) -> io::Result<PathBuf> {
        #[cfg(test)]
        if rel.strip_suffix("/exe").and_then(|pid| pid.parse::<u32>().ok())
            .is_some_and(|pid| self.denied_exe_pids.contains(&pid))
        {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "simulated EACCES"));
        }
        fs::read_link(self.root.join(rel))
    }

    fn read_dir(&self, rel: &str) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.root.join(rel))? {
            names.push(entry?.file_name());
        }
        Ok(names)
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and never fails.
    unsafe { libc::geteuid() }
}

struct Listen {
    ip: String,
    port: u16,
    uid: u32,
    inode: u64,
}

fn parse_listen(table: &str) -> Result<Vec<Listen>, VerifyError> {
    let mut lines = table.lines();
    let header = lines.next().ok_or(VerifyError::Unreadable)?;
    if !header.contains("local_address") {
        return Err(VerifyError::Unreadable);
    }
    let mut out = Vec::new();
    for line in lines {
        let row: Vec<&str> = line.split_ascii_whitespace().collect();
        if row.len() < 10 {
            return Err(VerifyError::Unreadable);
        }
        let (ip, port_hex) = row[1].rsplit_once(':').ok_or(VerifyError::Unreadable)?;
        if row[3] != "0A" {
            continue;
        }
        let port = u16::from_str_radix(port_hex, 16).map_err(|_| VerifyError::Unreadable)?;
        let uid = row[7].parse::<u32>().map_err(|_| VerifyError::Unreadable)?;
        let inode = row[9].parse::<u64>().map_err(|_| VerifyError::Unreadable)?;
        out.push(Listen {
            ip: ip.to_ascii_uppercase(),
            port,
            uid,
            inode,
        });
    }
    Ok(out)
}

// Connect only to the IPv4 listener. A single additional ::1 listener is
// harmless only after *both* socket inodes are proven to have the same PID.
fn listener_matches(view: &ProcView, declaration: &Declaration) -> Result<(u64, Option<u64>), VerifyError> {
    let port = declaration.target.1;
    let exact = |table: &str, ip: &str| -> Result<Option<u64>, VerifyError> {
        let mut found = None;
        for row in parse_listen(table)?.into_iter().filter(|r| r.port == port) {
            if row.ip != ip || found.is_some() {
                return Err(VerifyError::Ambiguous);
            }
            if row.uid != euid() {
                return Err(VerifyError::WrongOwner);
            }
            if row.inode == 0 {
                return Err(VerifyError::Unreadable);
            }
            found = Some(row.inode);
        }
        Ok(found)
    };
    let v4 = view.read_string("net/tcp").map_err(|_| VerifyError::Unreadable)?;
    let v4 = exact(&v4, "0100007F")?;
    let v6 = match view.read_string("net/tcp6") {
        Ok(table) => exact(&table, "00000000000000000000000001000000")?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(VerifyError::Unreadable),
    };
    let v4 = v4.ok_or(VerifyError::NotRunning)?;
    if v6 == Some(v4) {
        return Err(VerifyError::Ambiguous);
    }
    Ok((v4, v6))
}

fn parse_uid(status: &str) -> Option<u32> {
    let line = status.lines().find(|line| line.starts_with("Uid:"))?;
    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
    // Uid: real effective saved fs
    let real = fields.get(1)?.parse::<u32>().ok()?;
    let effective = fields.get(2)?.parse::<u32>().ok()?;
    let saved = fields.get(3)?.parse::<u32>().ok()?;
    let fsuid = fields.get(4)?.parse::<u32>().ok()?;
    (fields.len() == 5 && real == effective && real == saved && real == fsuid).then_some(real)
}

struct Proc {
    pid: u32,
    ppid: u32,
    comm: String,
    start_ticks: u64,
    uid: Option<u32>,
    dir_id: (u64, u64),
    // A live directory handle pins this procfs lookup during the checks.
    _dir: fs::File,
}

fn parse_stat(pid: u32, text: &str) -> Result<(String, u32, u64), VerifyError> {
    let open = text.find('(').ok_or(VerifyError::Unreadable)?;
    let close = text.rfind(')').ok_or(VerifyError::Unreadable)?;
    if close <= open {
        return Err(VerifyError::Unreadable);
    }
    let comm = text[open + 1..close].to_owned();
    let rest: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
    // After comm: state, ppid, pgrp, ...
    let ppid = rest.get(1).ok_or(VerifyError::Unreadable)?.parse::<u32>().map_err(|_| VerifyError::Unreadable)?;
    if text[..open].trim().parse::<u32>() != Ok(pid) {
        return Err(VerifyError::Unreadable);
    }
    // Field 22 of proc_pid_stat; rest starts at field 3 (state).
    let start = rest.get(19).and_then(|v| v.parse().ok()).ok_or(VerifyError::Unreadable)?;
    Ok((comm, ppid, start))
}

fn process(view: &ProcView, pid: u32) -> Result<Proc, VerifyError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let dir_path = view.root.join(pid.to_string());
    let unavailable = |error: io::Error| {
        if error.kind() == io::ErrorKind::NotFound {
            VerifyError::NotRunning
        } else {
            VerifyError::Unreadable
        }
    };
    let dir = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&dir_path).map_err(unavailable)?;
    let pinned = dir.metadata().map_err(unavailable)?;
    let dir_id = (pinned.dev(), pinned.ino());
    let stat = view.read_string(&format!("{pid}/stat")).map_err(unavailable)?;
    let (comm, ppid, start_ticks) = parse_stat(pid, &stat)?;
    let uid = view.read_string(&format!("{pid}/status")).ok().and_then(|status| parse_uid(&status));
    let live = fs::symlink_metadata(dir_path).map_err(unavailable)?;
    if !live.is_dir() || (live.dev(), live.ino()) != dir_id {
        return Err(VerifyError::Changed);
    }
    Ok(Proc { pid, ppid, comm, start_ticks, uid, dir_id, _dir: dir })
}

// Bounded parent chain: [P (backend), ..., Q (plugin), ..., Loader, ...].
fn chain(
    view: &ProcView,
    start: u32,
    service: Option<&LoaderService>,
    unit: Option<&SystemdLoaderUnit>,
) -> Result<Vec<Proc>, VerifyError> {
    let mut out = Vec::new();
    let mut pid = start;
    for _ in 0..64 {
        let current = process(view, pid)?;
        if out.iter().any(|seen: &Proc| seen.pid == pid) {
            return Err(VerifyError::NotLoaderOwned);
        }
        let next = current.ppid;
        let at_loader = loader_anchor(view, &current, service, unit);
        out.push(current);
        if at_loader || next == 0 || next == pid || next == 1 {
            break;
        }
        pid = next;
    }
    Ok(out)
}

fn environ_plugin(view: &ProcView, pid: u32) -> Result<(Option<String>, Option<String>), VerifyError> {
    let bytes = view.read(&format!("{pid}/environ")).map_err(|_| VerifyError::Unreadable)?;
    let mut name = None;
    let mut dir = None;
    for item in bytes.split(|b| *b == 0) {
        if item.is_empty() {
            continue;
        }
        let Some(eq) = item.iter().position(|b| *b == b'=') else {
            continue;
        };
        let (key, value) = (&item[..eq], &item[eq + 1..]);
        let slot = match key {
            b"DECKY_PLUGIN_NAME" => &mut name,
            b"DECKY_PLUGIN_DIR" => &mut dir,
            _ => continue,
        };
        let value = std::str::from_utf8(value).map_err(|_| VerifyError::WrongOwner)?;
        if slot.replace(value.to_owned()).is_some() {
            return Err(VerifyError::WrongOwner);
        }
    }
    Ok((name, dir))
}

fn loader_name(comm: &str) -> bool {
    let comm = comm.trim();
    comm == "PluginLoader" || comm.starts_with("Decky Loader")
}

fn dir_matches(raw: Option<&str>, canonical: &Path) -> bool {
    raw.is_some_and(|raw| fs::canonicalize(Path::new(raw)).is_ok_and(|candidate| candidate == canonical))
}

// Match a complete absolute path token inside `/proc/<pid>/cmdline`. Real
// Loader-launched plugin processes set a title like
// `Wine Cellar (/…/main.py)`; `/bin/backend` may be passed twice as argv
// entries. Require token boundaries so `/x/evil-main.py` cannot impersonate
// `/x/main.py`.
fn cmdline_has_path(raw: &str, expected: &Path) -> bool {
    let Some(expected) = expected.to_str() else {
        return false;
    };
    if expected.is_empty() {
        return false;
    }
    let bytes = raw.as_bytes();
    let mut from = 0usize;
    while let Some(offset) = raw[from..].find(expected) {
        let at = from + offset;
        let before = at == 0 || matches!(bytes[at - 1], b'\0' | b' ' | b'(' | b'[' | b'\'' | b'"');
        let after_index = at + expected.len();
        let after = after_index == bytes.len() || matches!(bytes[after_index], b'\0' | b' ' | b')' | b']' | b'\'' | b'"');
        if before && after {
            return true;
        }
        from = after_index;
        if from >= raw.len() {
            break;
        }
    }
    false
}

// Process titles describe roles; they never prove which executable is running.
// A Python helper is not a Loader anchor, even if its argv[0] looks like one.
const ROOT_HELPERS: [(&str, &str); 3] = [
    ("multiprocessing.forkserver", "main"),
    ("multiprocessing.resource_tracker", "main"),
    ("multiprocessing.spawn", "spawn_main"),
];

fn loader_anchor(
    view: &ProcView,
    proc: &Proc,
    service: Option<&LoaderService>,
    unit: Option<&SystemdLoaderUnit>,
) -> bool {
    let Some(service) = service else { return false };
    if proc.uid != Some(0) {
        return false;
    }
    let Ok(raw) = view.read_string(&format!("{}/cmdline", proc.pid)) else { return false };
    if ROOT_HELPERS.iter().any(|(module, _)| raw.contains(*module)) {
        return false;
    }
    let mut args = raw.trim_end_matches('\0').split('\0');
    let argv0 = args.next().unwrap_or("");
    if args.next().is_some() {
        return false;
    }
    let by_path = Path::new(argv0).is_absolute() && same_path(Path::new(argv0), &service.path);
    let by_title = argv0.starts_with("Decky Loader ")
        || (argv0 == "Decky Loader" && loader_name(&proc.comm));
    if !(by_path || by_title) {
        return false;
    }
    match service.check_pid_exe(view, proc.pid) {
        ExeCheck::Verified => true,
        ExeCheck::PermissionDenied => unit.is_some_and(|u| u.matches_cgroup(view, proc.pid)),
        ExeCheck::Failed => false,
    }
}

// Helpers are traversed only after a verified launcher and before a separately
// proven root anchor. No arbitrary argv substring, generic Python or extra
// shell statement identifies a supported multiprocessing entry point.
fn root_forkserver(view: &ProcView, p: &Proc) -> bool {
    if p.uid != Some(0) {
        return false;
    }
    let Ok(raw) = view.read_string(&format!("{}/cmdline", p.pid)) else { return false };
    root_helper_command(&raw)
}

fn root_helper_command(raw: &str) -> bool {
    let mut args = raw.strip_suffix('\0').unwrap_or(raw).split('\0').peekable();
    let Some(argv0) = args.next().filter(|s| !s.is_empty()) else {
        return false;
    };
    // These Python flags take no argument. Skip at most seven exact tokens;
    // never search the rest of argv for -c/-m, split bundles or skip operands.
    for _ in 0..7 {
        if !matches!(args.peek().copied(), Some("-B" | "-E" | "-I" | "-O" | "-s" | "-S" | "-u")) {
            break;
        }
        args.next();
    }
    match (args.next(), args.next()) {
        (Some("-m"), Some(module)) => args.next().is_none()
            && ROOT_HELPERS.iter().any(|(name, _)| module == *name),
        (Some("-c"), Some(code)) => {
            // Python 3.14 + PyInstaller forkserver appends the loader's own argv[0]
            // as sys.argv[1] after `-c <code>`. Never accept arbitrary trailing args.
            let trailing_ok = match args.next() {
                None | Some("--multiprocessing-fork") => true,
                Some(tail) => tail == argv0,
            };
            if !trailing_ok || args.next().is_some() {
                return false;
            }
            let code = code.trim_start();
            let code = code.strip_prefix("import sys;").map(str::trim_start).unwrap_or(code);
            let Some((import, call)) = code.split_once(';') else { return false };
            let call = call.trim();
            ROOT_HELPERS.iter().any(|(module, entry)| {
                import.trim_end() == format!("from {module} import {entry}")
                    && call.strip_prefix(*entry).and_then(|s| s.strip_prefix('('))
                        .and_then(|s| s.strip_suffix(')'))
                        .is_some_and(|body| !body.contains([';', '\n', '\r', '(', ')']))
            })
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExeCheck {
    Verified,
    PermissionDenied,
    Failed,
}

// Root-owned systemd unit for Decky PluginLoader. Used strictly as a fallback
// when /proc/<pid>/exe returns EACCES (never on NotFound or path mismatch).
struct SystemdLoaderUnit;

impl SystemdLoaderUnit {
    const CGROUP_LINE: &'static str = "0::/system.slice/plugin_loader.service";

    fn open(view: &ProcView, expected_loader: &Path) -> Option<Self> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        for unit_path in &view.systemd_unit_paths {
            let Ok(file) = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(unit_path)
            else {
                continue;
            };
            let Ok(meta) = file.metadata() else { continue };
            if !meta.is_file() || meta.uid() != view.service_owner() || meta.mode() & 0o022 != 0 {
                continue;
            }
            let mut content = String::new();
            if file.take(64 * 1024 + 1).read_to_string(&mut content).is_err()
                || content.len() > 64 * 1024
            {
                continue;
            }
            for line in content.lines() {
                let line = line.trim();
                let Some(raw_exec) = line.strip_prefix("ExecStart=") else { continue };
                let exec = raw_exec.trim().trim_start_matches(['-', '@', '+', '!']).trim();
                let exec = exec.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(exec);
                if exec.is_empty() || exec.chars().any(char::is_whitespace) {
                    continue;
                }
                let exec_path = Path::new(exec);
                if exec_path.is_absolute() && same_path_with_home_alias(exec_path, expected_loader) {
                    return Some(Self);
                }
            }
        }
        None
    }

    fn matches_cgroup(&self, view: &ProcView, pid: u32) -> bool {
        view.read_string(&format!("{pid}/cgroup"))
            .is_ok_and(|cg| cg.lines().any(|line| line.trim() == Self::CGROUP_LINE))
    }
}

fn same_path_with_home_alias(candidate: &Path, expected: &Path) -> bool {
    if same_path(candidate, expected) {
        return true;
    }
    if let Ok(tail) = expected.strip_prefix("/var/home") {
        let alt = Path::new("/home").join(tail);
        if candidate == alt || same_path(candidate, &alt) {
            return true;
        }
    }
    if let Ok(tail) = candidate.strip_prefix("/home") {
        let alt = Path::new("/var/home").join(tail);
        if alt == expected || same_path(&alt, expected) {
            return true;
        }
    }
    false
}

// Pin the exact installed regular file for this verification. A lookup alone
// could otherwise refer to a replacement by the time the second PID is read.
struct LoaderService {
    path: PathBuf,
    image: fs::File,
    expected_uid: u32,
}

impl LoaderService {
    fn open(view: &ProcView, plugin: &Path, unit: Option<&SystemdLoaderUnit>) -> Option<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let plugins = plugin.parent()?;
        if plugins.file_name()?.to_str()? != "plugins" {
            return None;
        }
        let path = plugins.parent()?.join("services/PluginLoader");
        let image = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path).ok()?;
        let m = image.metadata().ok()?;
        if !m.is_file() || m.mode() & 0o022 != 0 || m.mode() & 0o111 == 0 {
            return None;
        }
        let expected_uid = if m.uid() == view.service_owner() {
            view.service_owner()
        } else if m.uid() == euid() && unit.is_some() {
            euid()
        } else {
            return None;
        };
        Some(Self { path, image, expected_uid })
    }

    fn check_pid_exe(&self, view: &ProcView, pid: u32) -> ExeCheck {
        use std::os::unix::fs::MetadataExt;
        let rel = format!("{pid}/exe");
        let target = match view.read_link(&rel) {
            Ok(target) => target,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                return ExeCheck::PermissionDenied;
            }
            Err(_) => return ExeCheck::Failed,
        };
        if !target.is_absolute() || !same_path(&target, &self.path) {
            return ExeCheck::Failed;
        }
        let (Ok(image), Ok(installed), Ok(live)) = (
            self.image.metadata(), fs::symlink_metadata(&self.path), fs::metadata(view.root.join(rel)),
        ) else { return ExeCheck::Failed };
        let ok = installed.is_file() && image.uid() == self.expected_uid && image.mode() & 0o022 == 0
            && image.mode() & 0o111 != 0 && [installed, live].iter().all(|m| m.is_file()
                && m.dev() == image.dev() && m.ino() == image.ino());
        if ok { ExeCheck::Verified } else { ExeCheck::Failed }
    }

    #[cfg(test)]
    fn matches_pid(&self, view: &ProcView, pid: u32) -> bool {
        self.check_pid_exe(view, pid) == ExeCheck::Verified
    }
}

// An installed, root-owned system Python running the exact main.py as script
// is also admissible, but only when it still holds the verified script inode.
// -c, arbitrary script arguments and mutable process titles are not proof.
fn python_script_image(view: &ProcView, p: &Proc, raw: &str, main: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let rel = format!("{}/exe", p.pid);
    if !view.read_link(&rel).is_ok_and(|target| target.is_absolute() && same_path(&target, Path::new("/usr/bin/python3"))) {
        return false;
    }
    let path = view.root.join(rel);
    let Ok(image) = fs::metadata(&path) else { return false };
    let Ok(system) = fs::metadata("/usr/bin/python3") else { return false };
    if !image.is_file() || image.uid() != 0 || image.mode() & 0o022 != 0
        || image.dev() != system.dev() || image.ino() != system.ino() {
        return false;
    }
    let mut args = raw.strip_suffix('\0').unwrap_or(raw).split('\0');
    let Some(argv0) = args.next() else { return false };
    if !Path::new(argv0).is_absolute() || !same_path(Path::new(argv0), Path::new("/usr/bin/python3"))
        || !args.next().is_some_and(|arg| Path::new(arg).is_absolute() && same_path(Path::new(arg), main))
        || args.next().is_some() {
        return false;
    }
    let Ok(script) = fs::metadata(main) else { return false };
    let fd_dir = view.root.join(format!("{}/fd", p.pid));
    fs::read_dir(&fd_dir).is_ok_and(|mut fds| fds.by_ref().take(1024).any(|fd| {
        fd.ok().and_then(|fd| fs::metadata(fd.path()).ok())
            .is_some_and(|m| m.is_file() && m.dev() == script.dev() && m.ino() == script.ino())
    }))
}

// `/proc/<pid>/maps` escapes space, tab, newline and backslash in pathnames.
// The install directory may contain spaces ("Wine Cellar"), so decode before
// comparing. Only these four kernel escapes are relevant to a pathname.
fn unescape_maps_path(path: &str) -> String {
    path.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn same_path(candidate: &Path, expected: &Path) -> bool {
    // A replaced/deleted image is not the file just hashed on disk.
    if candidate.to_string_lossy().ends_with(" (deleted)") {
        return false;
    }
    if candidate == expected {
        return true;
    }
    match (fs::canonicalize(candidate), fs::canonicalize(expected)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn fex_image(view: &ProcView, pid: u32) -> bool {
    // Kernel-reported executable, never comm or page-supplied argv alone.
    view.read_link(&format!("{pid}/exe")).is_ok_and(|p| p == Path::new("/usr/bin/FEX"))
}

fn process_runs(view: &ProcView, pid: u32, backend_path: &Path) -> bool {
    if let Ok(exe) = view.read_link(&format!("{pid}/exe"))
        && same_path(&exe, backend_path)
    {
        return true;
    }
    if !fex_image(view, pid) {
        return false;
    }
    // Visible argv must match completely; maps cannot excuse unexpected args.
    if let Ok(raw) = view.read(&format!("{pid}/cmdline")) {
        return fex_guest_args(&raw, backend_path);
    }
    if let Ok(maps) = view.read_string(&format!("{pid}/maps")) {
        for line in maps.lines() {
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            if fields.len() == 6 && fields[1].as_bytes().get(2) == Some(&b'x')
                && same_path(Path::new(&unescape_maps_path(fields[5])), backend_path)
            {
                return true;
            }
        }
    }
    false
}

// FEX may repeat the exact canonical guest once. Refuse flags, empty or
// malformed fields, relative paths and arbitrary trailing arguments.
fn fex_guest_args(raw: &[u8], guest: &Path) -> bool {
    let mut args = raw.strip_suffix(&[0]).unwrap_or(raw).split(|b| *b == 0);
    let matches_guest = |arg: &[u8]| {
        std::str::from_utf8(arg).ok().map(Path::new)
            .is_some_and(|path| path.is_absolute() && same_path(path, guest))
    };
    args.next() == Some(b"/usr/bin/FEX".as_slice())
        && args.next().is_some_and(matches_guest)
        && args.next().is_none_or(matches_guest)
        && args.next().is_none()
}

// Accept the actual installed spelling as well as the canonical path. Only
// the OS-confirmed /home -> /var/home alias is derived when the caller
// supplied a canonical bundle directory. Never resolve arbitrary argv paths.
fn launcher_cmdline(raw: &str, plugin_dir: &Path, canonical: &Path) -> bool {
    let main = canonical.join("main.py");
    if cmdline_has_path(raw, &main) {
        return true;
    }
    let matches = |dir: &Path| dir.is_absolute()
        && fs::canonicalize(dir).is_ok_and(|d| d == canonical)
        && same_path(&dir.join("main.py"), &main)
        && cmdline_has_path(raw, &dir.join("main.py"));
    matches(plugin_dir) || canonical.strip_prefix("/var/home").is_ok_and(|tail| matches(&Path::new("/home").join(tail)))
}

// Never skip an arbitrary same-UID process. A supported wrapper must be the
// kernel-reported system FEX executable, acting on exactly the audited guest
// in this plugin, with both matching Loader environment fields.
fn fex_wrapper(
    view: &ProcView, p: &Proc, name: &str, dir: &Path, guest: &Path,
) -> bool {
    if p.uid != Some(euid()) || !fex_image(view, p.pid) {
        return false;
    }
    let Ok((plugin, directory)) = environ_plugin(view, p.pid) else { return false };
    if plugin.as_deref() != Some(name) || !dir_matches(directory.as_deref(), dir) {
        return false;
    }
    let Ok(raw) = view.read(&format!("{}/cmdline", p.pid)) else { return false };
    fex_guest_args(&raw, guest)
}

#[allow(clippy::too_many_arguments)]
fn verify_with(
    view: &ProcView,
    declaration: &Declaration,
    plugin_dir: &Path,
    backend_path: &Path,
) -> Result<BackendIdentity, VerifyFailure> {
    let (inode, ipv6_inode) = listener_matches(view, declaration).map_err(|e| e.at("listener"))?;
    let plugin_canonical = fs::canonicalize(plugin_dir).map_err(|_| VerifyError::Unreadable.at("plugin_directory"))?;

    // Identify the unique holder of every listener independently. A matching
    // UID is insufficient: two different same-user processes are ambiguous.
    let socket = format!("socket:[{inode}]");
    let socket6 = ipv6_inode.map(|n| format!("socket:[{n}]"));
    let mut holder = None;
    let mut holder6 = None;
    let mut fd_unreadable = false;
    let pids = view.read_dir("").map_err(|_| VerifyError::Unreadable.at("socket_holder"))?;
    for name in pids {
        let Some(pid) = name.to_str().filter(|s| s.bytes().all(|b| b.is_ascii_digit())).and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let uid = view.read_string(&format!("{pid}/status")).ok().and_then(|s| parse_uid(&s));
        let fds = match view.read_dir(&format!("{pid}/fd")) {
            Ok(fds) => fds,
            Err(_) => {
                fd_unreadable |= uid == Some(euid());
                continue;
            }
        };
        for fd in fds {
            let Some(fd) = fd.to_str() else {
                continue;
            };
            let Ok(target) = view.read_link(&format!("{pid}/fd/{fd}")) else {
                continue;
            };
            let target = target.to_string_lossy();
            let owner = if target == socket {
                &mut holder
            } else if socket6.as_deref() == Some(target.as_ref()) {
                &mut holder6
            } else {
                continue;
            };
            // A readable foreign (or unidentified) process sharing either
            // listener cannot be ignored just because the table UID matched.
            if uid.ok_or(VerifyError::Unreadable.at("socket_holder"))? != euid() {
                return Err(VerifyError::WrongOwner.at("socket_holder"));
            }
            if owner.replace(pid).is_some_and(|other| other != pid) {
                return Err(VerifyError::Ambiguous.at("socket_holder"));
            }
        }
    }
    let missing = if fd_unreadable { VerifyError::Unreadable } else { VerifyError::NotRunning };
    let pid = holder.ok_or_else(|| missing.at("socket_holder"))?;
    if ipv6_inode.is_some() && holder6.ok_or_else(|| missing.at("socket_holder"))? != pid {
        return Err(VerifyError::Ambiguous.at("socket_holder"));
    }

    let expected_loader = plugin_canonical
        .parent()
        .filter(|p| p.file_name().and_then(|s| s.to_str()) == Some("plugins"))
        .and_then(|p| p.parent())
        .map(|hb| hb.join("services/PluginLoader"));
    let unit = expected_loader
        .as_deref()
        .and_then(|loader| SystemdLoaderUnit::open(view, loader));
    let service = LoaderService::open(view, &plugin_canonical, unit.as_ref());
    let trace = chain(view, pid, service.as_ref(), unit.as_ref()).map_err(|e| e.at("lineage"))?;
    let Some(first) = trace.first() else {
        return Err(VerifyError::NotRunning.at("lineage"));
    };
    if first.uid != Some(euid()) {
        return Err(VerifyError::WrongOwner.at("backend_uid"));
    }

    if !process_runs(view, pid, backend_path) {
        return Err(VerifyError::ContentUnverified.at("backend_image"));
    }

    let name = declaration.plugin_name;
    let (p_name, p_dir) = environ_plugin(view, pid).map_err(|e| e.at("backend_environment"))?;
    if p_name.as_deref() != Some(name) || !dir_matches(p_dir.as_deref(), &plugin_canonical) {
        return Err(VerifyError::WrongOwner.at("backend_environment"));
    }

    let main = plugin_canonical.join("main.py");
    let mut launcher_seen = false;
    let mut wrappers = 0usize;
    let mut root_helpers = 0usize;
    for (index, node) in trace.iter().enumerate().skip(1) {
        if loader_anchor(view, node, service.as_ref(), unit.as_ref()) {
            if !launcher_seen {
                return Err(VerifyError::WrongOwner.at("launcher_missing"));
            }
            // Do not combine observations across reparenting or PID reuse.
            for prior in &trace[..=index] {
                let now = process(view, prior.pid).map_err(|_| VerifyError::Changed.at("lineage_recheck"))?;
                if (prior.ppid, prior.start_ticks, prior.dir_id, prior.uid, &prior.comm)
                    != (now.ppid, now.start_ticks, now.dir_id, now.uid, &now.comm)
                {
                    return Err(VerifyError::Changed.at("lineage_recheck"));
                }
            }
            let lineage = trace[..=index].iter().map(|p| (p.pid, p.start_ticks, p.dir_id)).collect();
            return Ok(BackendIdentity { pid, inode, lineage });
        }
        // Between launcher and listener only an exact FEX invocation of the
        // backend is allowed; between launcher and loader only its main.py.
        let guest = if launcher_seen { main.as_path() } else { backend_path };
        if root_helpers == 0 && fex_wrapper(view, node, name, &plugin_canonical, guest) {
            wrappers += 1;
            if wrappers > 4 {
                return Err(VerifyError::NotLoaderOwned.at("wrapper_limit"));
            }
            continue;
        }
        if launcher_seen {
            if root_helpers < 2 && root_forkserver(view, node) {
                root_helpers += 1;
                continue;
            }
            return Err(VerifyError::NotLoaderOwned.at("loader_ancestry"));
        }
        let command = view.read_string(&format!("{}/cmdline", node.pid))
            .map_err(|_| VerifyError::Unreadable.at("launcher_command"))?;
        let launcher_uid_ok = node.uid == Some(euid()) || node.uid == Some(0);
        // FEX is never itself evidence of the approved plugin launcher.
        if !launcher_uid_ok || fex_image(view, node.pid)
            || !launcher_cmdline(&command, plugin_dir, &plugin_canonical)
        {
            return Err(VerifyError::WrongOwner.at("launcher_role"));
        }
        let titled = node.comm.trim() == name || command.starts_with(&format!("{name} ("));
        let env_ok = match environ_plugin(view, node.pid) {
            Ok((None, None)) | Err(VerifyError::Unreadable) if titled => false,
            Ok((plugin, directory)) if plugin.as_deref() == Some(name)
                && dir_matches(directory.as_deref(), &plugin_canonical) => true,
            _ => return Err(VerifyError::WrongOwner.at("launcher_environment")),
        };
        if !titled && !env_ok {
            return Err(VerifyError::WrongOwner.at("launcher_environment"));
        }
        let loader_check = service
            .as_ref()
            .map_or(ExeCheck::Failed, |s| s.check_pid_exe(view, node.pid));
        let image_ok = match loader_check {
            ExeCheck::Verified => node.uid == Some(euid()),
            ExeCheck::PermissionDenied => unit
                .as_ref()
                .is_some_and(|u| u.matches_cgroup(view, node.pid) && u.matches_cgroup(view, pid)),
            ExeCheck::Failed => node.uid == Some(euid()) && python_script_image(view, node, &command, &main),
        };
        if !image_ok {
            return Err(VerifyError::WrongOwner.at("launcher_image"));
        }
        launcher_seen = true;
    }
    Err(VerifyError::NotLoaderOwned.at("loader_ancestry"))
}

struct Established {
    local_ip: String,
    local_port: u16,
    rem_ip: String,
    rem_port: u16,
    uid: u32,
    inode: u64,
}

fn parse_established(table: &str) -> Result<Vec<Established>, VerifyError> {
    let mut lines = table.lines();
    let header = lines.next().ok_or(VerifyError::Unreadable)?;
    if !header.contains("local_address") || !header.contains("rem_address") {
        return Err(VerifyError::Unreadable);
    }
    let mut out = Vec::new();
    for line in lines {
        let row: Vec<&str> = line.split_ascii_whitespace().collect();
        if row.len() < 10 {
            return Err(VerifyError::Unreadable);
        }
        if row[3] != "01" {
            continue;
        }
        let (local_ip, local_port_hex) = row[1].rsplit_once(':').ok_or(VerifyError::Unreadable)?;
        let (rem_ip, rem_port_hex) = row[2].rsplit_once(':').ok_or(VerifyError::Unreadable)?;
        let local_port = u16::from_str_radix(local_port_hex, 16).map_err(|_| VerifyError::Unreadable)?;
        let rem_port = u16::from_str_radix(rem_port_hex, 16).map_err(|_| VerifyError::Unreadable)?;
        let uid = row[7].parse::<u32>().map_err(|_| VerifyError::Unreadable)?;
        let inode = row[9].parse::<u64>().map_err(|_| VerifyError::Unreadable)?;
        out.push(Established {
            local_ip: local_ip.to_ascii_uppercase(),
            local_port,
            rem_ip: rem_ip.to_ascii_uppercase(),
            rem_port,
            uid,
            inode,
        });
    }
    Ok(out)
}

pub(super) fn verify(
    view: &ProcView,
    declaration: &Declaration,
    plugin_dir: &Path,
    backend_path: &Path,
    expected: Option<&BackendIdentity>,
) -> Result<BackendIdentity, VerifyFailure> {
    let identity = verify_with(view, declaration, plugin_dir, backend_path)?;
    if let Some(expected) = expected
        && (*expected != identity)
    {
        return Err(VerifyError::Changed.at("identity_recheck"));
    }
    Ok(identity)
}

fn verify_connected_peer_with(
    view: &ProcView,
    local_port: u16,
    target_port: u16,
    expected_pid: u32,
) -> Result<(), VerifyError> {
    if local_port == 0 || target_port == 0 || local_port == target_port {
        return Err(VerifyError::Ambiguous);
    }
    let table = view.read_string("net/tcp").map_err(|_| VerifyError::Unreadable)?;
    let mut candidate = None;
    for row in parse_established(&table)? {
        if row.local_ip != "0100007F"
            || row.local_port != target_port
            || row.rem_ip != "0100007F"
            || row.rem_port != local_port
        {
            continue;
        }
        if candidate.is_some() {
            return Err(VerifyError::Ambiguous);
        }
        if row.uid != euid() {
            return Err(VerifyError::WrongOwner);
        }
        if row.inode == 0 {
            return Err(VerifyError::Unreadable);
        }
        candidate = Some(row.inode);
    }
    let inode = candidate.ok_or(VerifyError::NotRunning)?;
    let fds = view.read_dir(&format!("{expected_pid}/fd")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            VerifyError::WrongOwner
        } else {
            VerifyError::Unreadable
        }
    })?;
    let expected_socket = format!("socket:[{inode}]");
    let mut any_unreadable = false;
    for fd in fds {
        let Some(fd) = fd.to_str() else {
            continue;
        };
        match view.read_link(&format!("{expected_pid}/fd/{fd}")) {
            Ok(target) => {
                if target.to_string_lossy() == expected_socket {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => any_unreadable = true,
        }
    }
    Err(if any_unreadable {
        VerifyError::Unreadable
    } else {
        VerifyError::WrongOwner
    })
}

/// Verify after connect/handshake that the established loopback server socket
/// (`local = 127.0.0.1:target_port`, `rem = 127.0.0.1:local_port`) belongs to
/// the verified backend process `expected_pid`.
pub(super) fn verify_connected_peer(
    local_port: u16,
    target_port: u16,
    expected_pid: u32,
) -> Result<(), VerifyError> {
    verify_connected_peer_with(&ProcView::real(), local_port, target_port, expected_pid)
}

fn daemon_binary_matches(raw: &str, allowed_names: &[&str]) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    allowed_names.iter().any(|&name| {
        lower == name
            || lower.starts_with(&format!("{name}-"))
            || lower.starts_with(&format!("{name}_"))
    })
}

/// Locate a root-owned (`uid == 0`) allowlisted daemon (such as `Decky Clash ARM64`'s
/// `mihomo` / `clash`) using ONLY world-readable procfs files (`status`, `comm`,
/// `cmdline`) so unprivileged callers never hit `EACCES` on `/proc/<root_pid>/fd`.
pub(super) fn find_allowlisted_root_daemon_pid(
    proc_root: &Path,
    allowed_names: &[&str],
) -> Result<u32, VerifyError> {
    let entries = fs::read_dir(proc_root).map_err(|_| VerifyError::Unreadable)?;
    let mut preferred: Option<u32> = None;
    let mut fallback: Option<u32> = None;

    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let pid_dir = entry.path();
        let Ok(status) = fs::read_to_string(pid_dir.join("status")) else {
            continue;
        };
        if parse_uid(&status) != Some(0) {
            continue;
        }
        let comm = fs::read_to_string(pid_dir.join("comm")).unwrap_or_default();
        let cmdline_bytes = fs::read(pid_dir.join("cmdline")).unwrap_or_default();
        let cmdline_lossy = String::from_utf8_lossy(&cmdline_bytes);
        if cmdline_lossy
            .replace('\\', "/")
            .to_ascii_lowercase()
            .contains("/run/vela-npu/power")
        {
            continue;
        }
        let argv0_base = cmdline_bytes
            .split(|&b| b == 0)
            .next()
            .and_then(|raw| std::str::from_utf8(raw).ok())
            .and_then(|s| Path::new(s).file_name().and_then(|n| n.to_str()))
            .unwrap_or("");
        if !daemon_binary_matches(&comm, allowed_names)
            && !daemon_binary_matches(argv0_base, allowed_names)
        {
            continue;
        }
        let lower_cmd = cmdline_lossy.to_ascii_lowercase();
        if lower_cmd.contains("decky clash") || lower_cmd.contains("homebrew/plugins") {
            if preferred.is_none() {
                preferred = Some(pid);
            }
        } else if fallback.is_none() {
            fallback = Some(pid);
        }
    }

    preferred.or(fallback).ok_or(VerifyError::WrongOwner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    // Older fixtures assert the public bridge reason, not the diagnostic step.
    fn verify(
        view: &ProcView, declaration: &Declaration, plugin_dir: &Path,
        backend: &Path, expected: Option<&BackendIdentity>,
    ) -> Result<BackendIdentity, VerifyError> {
        super::verify(view, declaration, plugin_dir, backend, expected).map_err(|f| f.reason)
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        proc_root: PathBuf,
        plugin_dir: PathBuf,
        backend_path: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("proc");
            fs::create_dir_all(root.join("net")).unwrap();
            // The real install folder can contain a space; exercise that in
            // every test (and the maps \040 escaping below).
            let plugin_dir = tmp.path().join("var/home/armada/homebrew/plugins/Wine Cellar");
            fs::create_dir_all(plugin_dir.join("bin")).unwrap();
            let backend_path = plugin_dir.join("bin/backend");
            fs::write(&backend_path, b"backend-elf").unwrap();
            let backend_path = fs::canonicalize(backend_path).unwrap();
            let plugin_dir = fs::canonicalize(plugin_dir).unwrap();
            Self {
                _tmp: tmp,
                proc_root: root,
                plugin_dir,
                backend_path,
            }
        }

        fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
            let path = self.proc_root.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, bytes).unwrap();
        }

        fn tcp(&self, rows: &[(&str, &str, u32, u64)]) {
            let mut table = String::from("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n");
            for (index, (ip, port, uid, inode)) in rows.iter().enumerate() {
                table.push_str(&format!(
                    "  {index}: {ip}:{port} 00000000:0000 0A 00000000:00000000 00:00000000 00000000 {uid} 0 {inode}\n"
                ));
            }
            self.write("net/tcp", table);
        }

        fn tcp6(&self, rows: &[(&str, &str, u32, u64)]) {
            let mut table = String::from("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n");
            for (index, (ip, port, uid, inode)) in rows.iter().enumerate() {
                table.push_str(&format!(
                    "  {index}: {ip}:{port} 00000000:0000 0A 00000000:00000000 00:00000000 00000000 {uid} 0 {inode}\n"
                ));
            }
            self.write("net/tcp6", table);
        }

        fn process_uid(&self, pid: u32, ppid: u32, comm: &str, uid: u32, env: Option<&[(&str, &str)]>, environ: bool) {
            self.write(&format!("{pid}/stat"), format!("{pid} ({comm}) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 20 0 1 0 1 0 0 0\n"));
            self.write(
                &format!("{pid}/status"),
                format!("Name:\t{comm}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
            );
            if environ {
                if let Some(env) = env {
                    let mut bytes = Vec::new();
                    for (key, value) in env {
                        bytes.extend_from_slice(key.as_bytes());
                        bytes.push(b'=');
                        bytes.extend_from_slice(value.as_bytes());
                        bytes.push(0);
                    }
                    self.write(&format!("{pid}/environ"), bytes);
                } else {
                    // Real procfs exposes the file; an absent plugin
                    // environment is different from an unreadable one.
                    self.write(&format!("{pid}/environ"), []);
                }
            }
        }

        fn process(&self, pid: u32, ppid: u32, comm: &str, env: Option<&[(&str, &str)]>) {
            self.process_uid(pid, ppid, comm, euid(), env, true);
        }

        // Simulates root-owned/unreadable environ (real Q and Loader).
        fn process_opaque(&self, pid: u32, ppid: u32, comm: &str, uid: u32) {
            self.process_uid(pid, ppid, comm, uid, None, false);
        }

        fn cmdline(&self, pid: u32, raw: &str) {
            self.write(&format!("{pid}/cmdline"), raw.as_bytes());
        }

        fn hold(&self, pid: u32, inode: u64) {
            self.hold_fd(pid, 7, inode);
        }

        fn hold_fd(&self, pid: u32, fd: u32, inode: u64) {
            fs::create_dir_all(self.proc_root.join(format!("{pid}/fd"))).unwrap();
            symlink(format!("socket:[{inode}]"), self.proc_root.join(format!("{pid}/fd/{fd}"))).unwrap();
        }

        fn tcp_raw(&self, rows: &[(&str, &str, &str, &str, &str, u32, u64)]) {
            let mut table = String::from("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n");
            for (index, (loc_ip, loc_port, rem_ip, rem_port, state, uid, inode)) in rows.iter().enumerate() {
                table.push_str(&format!(
                    "  {index}: {loc_ip}:{loc_port} {rem_ip}:{rem_port} {state} 00000000:00000000 00:00000000 00000000 {uid} 0 {inode}\n"
                ));
            }
            self.write("net/tcp", table);
        }

        fn runs_exe(&self, pid: u32, exe: &Path) {
            fs::create_dir_all(self.proc_root.join(pid.to_string())).unwrap();
            symlink(exe, self.proc_root.join(format!("{pid}/exe"))).unwrap();
        }

        fn install_loader(&self) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let loader = self._tmp.path().join("var/home/armada/homebrew/services/PluginLoader");
            fs::create_dir_all(loader.parent().unwrap()).unwrap();
            fs::write(&loader, b"fixture loader image").unwrap();
            fs::set_permissions(&loader, fs::Permissions::from_mode(0o755)).unwrap();
            loader
        }

        fn default_tree(&self, name: &str, dir: &Path, loader_comm: &str) {
            let inode = 4242;
            self.tcp(&[("0100007F", TCP_PORT_HEX, euid(), inode)]);
            self.tcp6(&[]);
            // Real shape: P=2000 (FEX/backend, uid=euid, env readable),
            // Q=1500 (Wine Cellar, uid=euid, environ unreadable),
            // L=1000 (root Loader, env unreadable).
            self.process(
                2000,
                1500,
                "backend",
                Some(&[("DECKY_PLUGIN_NAME", name), ("DECKY_PLUGIN_DIR", dir.to_str().unwrap())]),
            );
            let backend = self.backend_path.display();
            self.cmdline(2000, &format!("/usr/bin/FEX\0{backend}\0{backend}\0"));
            self.runs_exe(2000, Path::new("/usr/bin/FEX"));
            let mapped = self.backend_path.to_string_lossy().replace(' ', "\\040");
            self.write(
                "2000/maps",
                format!("559d60b98000-559d60d2b000 r-xp 00021000 00:23 296206 {mapped}\n"),
            );
            self.process_opaque(1500, 1000, "Wine Cellar", euid());
            self.cmdline(1500, &format!("Wine Cellar ({})", dir.join("main.py").display()));
            self.process_opaque(1000, 0, loader_comm, 0);
            let loader = self.install_loader();
            self.runs_exe(1500, &loader);
            self.runs_exe(1000, &loader);
            if loader_comm == "PluginLoader" {
                self.cmdline(1000, &format!("{}\0", loader.display()));
            } else {
                self.cmdline(1000, loader_comm);
            }
            self.hold(2000, inode);
        }
    }

    fn verify_default(f: &Fixture) -> Result<BackendIdentity, VerifyError> {
        verify(
            &ProcView::at(f.proc_root.clone()),
            &declaration(),
            &f.plugin_dir,
            &f.backend_path,
            None,
        )
    }

    fn declaration() -> Declaration {
        Declaration {
            id: "test-local-read",
            plugin_name: "Wine Cellar",
            plugin_version: "0.1.7",
            frontend_sha256: "f",
            launcher_sha256: "l",
            backend_sha256: None,
            backend_path: &["bin", "backend"],
            url: "ws://localhost:8887/",
            target: ("127.0.0.1", 8887),
            protocol: super::super::declaration::Protocol::WineCellarV1,
            capability: "wine_cellar.local.read",
            disclosure: "test",
        }
    }

    #[test]
    fn accepts_a_verified_loader_owned_backend_and_returns_identity() {
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        // Q's environment need not be readable, but its image and the
        // root anchor's image must both be independently verifiable.
        assert!(!f.proc_root.join("1500/environ").exists());
        assert!(!f.proc_root.join("1000/environ").exists());
        let identity = verify_default(&f).unwrap();
        assert_eq!((identity.pid, identity.inode), (2000, 4242));
        assert_eq!(identity.lineage.iter().map(|p| p.0).collect::<Vec<_>>(), [2000, 1500, 1000]);

        // Loader may also be reported as "Decky Loader ...".
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "Decky Loader");
        assert!(verify_default(&f).is_ok());

        // Root Loader with a non-Loader cmdline is not an anchor.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.cmdline(1000, "/usr/bin/bash\0");
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));

        // A same-euid fake "PluginLoader" cannot replace the root Loader.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        let fake_loader_uid = if euid() == 0 { 1 } else { euid() };
        f.process_opaque(1000, 0, "PluginLoader", fake_loader_uid);
        f.cmdline(1000, "/var/home/armada/homebrew/services/PluginLoader\0");
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));
    }

    #[test]
    fn missing_or_ambiguous_listeners_fail_closed() {
        let f = Fixture::new();
        f.tcp(&[]);
        f.tcp6(&[]);
        assert_eq!(verify_default(&f), Err(VerifyError::NotRunning));

        // Wildcard IPv4 listener can also accept 127.0.0.1: ambiguous.
        let f = Fixture::new();
        f.tcp(&[("00000000", TCP_PORT_HEX, euid(), 1)]);
        f.tcp6(&[]);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));

        // Two loopback listeners/reuseport: ambiguous.
        let f = Fixture::new();
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), 1), ("0100007F", TCP_PORT_HEX, euid(), 2)]);
        f.tcp6(&[]);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));

        // A wildcard IPv6 listener never counts as a loopback companion.
        let f = Fixture::new();
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), 4242)]);
        f.tcp6(&[("00000000000000000000000000000000", TCP_PORT_HEX, euid(), 9)]);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));

        // Listener owned by another user is not ours.
        let f = Fixture::new();
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid().wrapping_add(1), 4242)]);
        f.tcp6(&[]);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // Unreadable/absent proc table.
        let f = Fixture::new();
        assert_eq!(verify_default(&f), Err(VerifyError::Unreadable));
    }

    #[test]
    fn dual_stack_must_have_the_same_unique_holder() {
        const V6: &str = "00000000000000000000000001000000";
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.tcp6(&[(V6, TCP_PORT_HEX, euid(), 4343)]);
        f.hold_fd(2000, 9, 4343);
        let id = verify_default(&f).unwrap();
        assert_eq!((id.pid, id.inode), (2000, 4242));
        // Same UID is not sufficient; a second owner of either socket fails.
        f.process(3000, 0, "other", None);
        f.hold(3000, 4343);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));
        fs::remove_file(f.proc_root.join("2000/fd/9")).unwrap();
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));
        f.process_uid(3000, 0, "other", euid().wrapping_add(1), None, true);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));
        f.tcp6(&[(V6, TCP_PORT_HEX, euid().wrapping_add(1), 4343)]);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));
        f.tcp6(&[(V6, TCP_PORT_HEX, euid(), 4343), (V6, TCP_PORT_HEX, euid(), 4444)]);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));
    }

    #[test]
    fn fex_hops_require_the_exact_image_guest_plugin_and_stable_lineage() {
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        let env = [("DECKY_PLUGIN_NAME", "Wine Cellar"), ("DECKY_PLUGIN_DIR", f.plugin_dir.to_str().unwrap())];
        f.process(2000, 1700, "backend", Some(&env));
        f.process(1700, 1500, "FEX", Some(&env));
        f.cmdline(1700, &format!("/usr/bin/FEX\0{}\0", f.backend_path.display()));
        f.runs_exe(1700, Path::new("/usr/bin/FEX"));
        f.process_opaque(1500, 1300, "Wine Cellar", euid());
        f.process(1300, 1000, "FEX", Some(&env));
        f.cmdline(1300, &format!("/usr/bin/FEX\0{}\0", f.plugin_dir.join("main.py").display()));
        f.runs_exe(1300, Path::new("/usr/bin/FEX"));
        let first = verify_default(&f).unwrap();
        assert_eq!(first.lineage.iter().map(|p| p.0).collect::<Vec<_>>(), [2000, 1700, 1500, 1300, 1000]);
        f.process_opaque(1500, 1000, "Wine Cellar", euid());
        assert_eq!(verify(&ProcView::at(f.proc_root.clone()), &declaration(), &f.plugin_dir, &f.backend_path, Some(&first)),
            Err(VerifyError::Changed));
        f.process_opaque(1500, 1300, "Wine Cellar", euid());
        f.cmdline(1300, "/usr/bin/FEX\0/unrelated/main.py\0");
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));
        f.cmdline(1300, &format!("/usr/bin/FEX\0{}\0", f.plugin_dir.join("main.py").display()));
        f.process(1300, 1000, "FEX", Some(&[("DECKY_PLUGIN_NAME", "Other")]));
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));
        f.process(1300, 1000, "FEX", Some(&env));
        fs::remove_file(f.proc_root.join("1300/exe")).unwrap();
        f.runs_exe(1300, Path::new("/tmp/FEX"));
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));
    }

    // Device-shaped procfs fixture; every file, inode and PID below is local
    // test data. The /home symlink is relative to this fixture, not the host.
    fn odin_forkserver_tree(f: &Fixture) -> PathBuf {
        let tmp = f._tmp.path();
        symlink(tmp.join("var/home"), tmp.join("home")).unwrap();
        let alias = tmp.join("home/armada/homebrew/plugins/Wine Cellar");
        fs::write(f.plugin_dir.join("main.py"), b"# fixture\n").unwrap();
        let loader = f.install_loader();
        let env = [("DECKY_PLUGIN_NAME", "Wine Cellar"), ("DECKY_PLUGIN_DIR", alias.to_str().unwrap())];
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), 4242)]);
        f.tcp6(&[]);
        f.process(2192, 2144, "FEX", Some(&env));
        f.runs_exe(2192, Path::new("/usr/bin/FEX"));
        f.cmdline(2192, &format!("/usr/bin/FEX\0{}\0{}\0",
            f.backend_path.display(), alias.join("bin/backend").display()));
        f.hold(2192, 4242);
        f.process(2144, 2106, "python3", Some(&env));
        f.runs_exe(2144, &loader);
        f.cmdline(2144, &format!("{}\0", alias.join("main.py").display()));
        f.process_opaque(2106, 2065, "PluginLoader", 0);
        f.cmdline(2106, "/usr/bin/python3\0-c\0from multiprocessing.forkserver import main; main(3, 4, [])\0");
        f.process_opaque(2065, 2014, "Decky Loader", 0);
        f.runs_exe(2065, &loader);
        f.cmdline(2065, "Decky Loader v3.3.1\0");
        f.process_opaque(2014, 1, "PluginLoader", 0);
        f.runs_exe(2014, &loader);
        f.cmdline(2014, &format!("{}\0", tmp.join("home/armada/homebrew/services/PluginLoader").display()));
        alias
    }

    fn verify_odin(f: &Fixture, alias: &Path) -> Result<BackendIdentity, VerifyError> {
        verify(&ProcView::at(f.proc_root.clone()), &declaration(), alias, &f.backend_path, None)
    }

    #[test]
    fn odin_forkserver_home_alias_and_duplicate_guest_reach_a_real_root_anchor() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let id = verify_odin(&f, &alias).unwrap();
        // 2065 is already a root Loader anchor, so its parent is not required.
        assert_eq!(id.lineage.iter().map(|p| p.0).collect::<Vec<_>>(), [2192, 2144, 2106, 2065]);
        // A second helper is allowed; its Loader-looking name is not an anchor.
        f.cmdline(2065, "/opt/PluginLoader\0-m\0multiprocessing.forkserver\0");
        let id = verify_odin(&f, &alias).unwrap();
        assert_eq!(id.lineage.iter().map(|p| p.0).collect::<Vec<_>>(), [2192, 2144, 2106, 2065, 2014]);
        // A third helper is rejected even with an otherwise valid anchor above it.
        f.process_opaque(2014, 1800, "PluginLoader", 0);
        f.cmdline(2014, "/opt/PluginLoader\0-m\0multiprocessing.forkserver\0");
        f.process_opaque(1800, 1, "PluginLoader", 0);
        f.runs_exe(1800, &f._tmp.path().join("var/home/armada/homebrew/services/PluginLoader"));
        f.cmdline(1800, &format!("{}\0", f._tmp.path().join("var/home/armada/homebrew/services/PluginLoader").display()));
        assert_eq!(verify_odin(&f, &alias), Err(VerifyError::NotLoaderOwned));
    }

    #[test]
    fn odin_forkserver_requires_root_audited_paths_and_live_launcher_image() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let d = alias.to_str().unwrap();
        let env = [("DECKY_PLUGIN_NAME", "Wine Cellar"), ("DECKY_PLUGIN_DIR", d)];
        let guest = f.backend_path.display();
        f.process_opaque(2106, 2065, "PluginLoader", 1001);
        assert_eq!(verify_odin(&f, &alias), Err(VerifyError::NotLoaderOwned));
        f.process_opaque(2106, 2065, "PluginLoader", 0);
        f.cmdline(2192, &format!("/usr/bin/FEX\0{guest}\0{guest}\0extra\0"));
        assert_eq!(verify_odin(&f, &alias), Err(VerifyError::ContentUnverified));
        f.cmdline(2192, &format!("/usr/bin/FEX\0{guest}\0"));
        f.process(2144, 2106, "python3", Some(&[("DECKY_PLUGIN_NAME","Wine Cellar"),
            ("DECKY_PLUGIN_DIR", f._tmp.path().to_str().unwrap())]));
        assert_eq!(verify_odin(&f, &alias), Err(VerifyError::WrongOwner));
        f.process(2144, 2106, "python3", Some(&env));
        fs::remove_file(f.proc_root.join("2144/exe")).unwrap();
        assert_eq!(verify_odin(&f, &alias), Err(VerifyError::WrongOwner));
    }

    fn odin_denied(f: &Fixture, alias: &Path, denied: &[u32]) -> Result<BackendIdentity, VerifyError> {
        let mut view = ProcView::at(f.proc_root.clone());
        view.denied_exe_pids.extend_from_slice(denied);
        verify(&view, &declaration(), alias, &f.backend_path, None)
    }

    #[test]
    fn root_helper_flags_are_bounded_and_do_not_change_the_command() {
        let module = "multiprocessing.forkserver";
        for flag in ["-B", "-E", "-I", "-O", "-s", "-S", "-u"] {
            assert!(root_helper_command(&format!("python3\0{flag}\0-m\0{module}\0")));
            assert!(root_helper_command(&format!(
                "python3\0{flag}\0-c\0from {module} import main; main(3, 4, [])\0")));
        }
        assert!(root_helper_command("p\0-u\0-B\0-E\0-I\0-O\0-s\0-S\0-m\0multiprocessing.spawn\0"));
        for raw in [
            "p\0-u\0-u\0-u\0-u\0-u\0-u\0-u\0-u\0-m\0multiprocessing.spawn\0",
            "p\0-uB\0-m\0multiprocessing.spawn\0",
            "p\0-W\0ignore\0-m\0multiprocessing.spawn\0",
            "p\0--\0-m\0multiprocessing.spawn\0",
            "p\0-u\0-m\0multiprocessing.spawn\0\0",
            "p\0-u\0-c\0from multiprocessing.forkserver import main; main(); other()\0",
        ] {
            assert!(!root_helper_command(raw));
        }
    }

    #[test]
    fn odin_service_labels_cannot_replace_live_image_proof() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        f.cmdline(2106, "/usr/bin/python3\0-u\0-c\0from multiprocessing.forkserver import main; main(3, 4, [])\0");
        let check = |view: &ProcView| super::verify(view, &declaration(), &alias, &f.backend_path, None);
        let mut view = ProcView::at(f.proc_root.clone());
        assert!(check(&view).is_ok()); // both images independently proven
        for group in ["0::/system.slice/plugin_loader.service\n", "0::/user.slice/plugin_loader.service\n"] {
            for pid in [2192, 2144, 2106, 2065, 2014] {
                f.write(&format!("{pid}/cgroup"), group);
            }
            view.denied_exe_pids = vec![2144, 2065, 2014];
            assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
            view.denied_exe_pids = vec![2065, 2014];
            assert_eq!(check(&view), Err(VerifyError::NotLoaderOwned.at("loader_ancestry")));
        }
        view.denied_exe_pids.clear();
        assert!(check(&view).is_ok());
        // The root-owned service-file requirement is not the launcher's uid.
        // Simulate an installed file with the wrong owner without chown.
        view.fixture_root_uid = Some(euid().wrapping_add(1));
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
        view.fixture_root_uid = Some(euid());
        fs::remove_file(f.proc_root.join("2144/exe")).unwrap();
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
    }

    #[test]
    fn w20_odin3_eacces_with_root_systemd_unit_and_cgroup_succeeds_and_rejects_forgeries() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        f.cmdline(2106, "/usr/bin/python3\0-u\0-c\0from multiprocessing.forkserver import main; main(3, 4, [])\0");
        let loader_bin = fs::canonicalize(f.plugin_dir.parent().unwrap().parent().unwrap().join("services/PluginLoader")).unwrap();
        let unit_file = f._tmp.path().join("plugin_loader.service");
        fs::write(&unit_file, format!("[Service]\nExecStart={}\n", loader_bin.display())).unwrap();
        fs::set_permissions(&unit_file, fs::Permissions::from_mode(0o644)).unwrap();

        for pid in [2192, 2144, 2106, 2065, 2014] {
            f.write(&format!("{pid}/cgroup"), "0::/system.slice/plugin_loader.service\n");
        }
        let check = |view: &ProcView| super::verify(view, &declaration(), &alias, &f.backend_path, None);

        let mut view = ProcView::at(f.proc_root.clone());
        view.systemd_unit_paths = vec![unit_file.clone()];
        view.denied_exe_pids = vec![2144, 2065, 2014];
        assert!(check(&view).is_ok(), "Odin3 EACCES chain with valid root unit + cgroup must pass");

        // Negative 1: user.slice cgroup is rejected.
        f.write("2144/cgroup", "0::/user.slice/plugin_loader.service\n");
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
        f.write("2144/cgroup", "0::/system.slice/plugin_loader.service\n");
        f.write("2065/cgroup", "0::/user.slice/plugin_loader.service\n");
        f.write("2014/cgroup", "0::/user.slice/plugin_loader.service\n");
        assert_eq!(check(&view), Err(VerifyError::NotLoaderOwned.at("loader_ancestry")));
        f.write("2065/cgroup", "0::/system.slice/plugin_loader.service\n");
        f.write("2014/cgroup", "0::/system.slice/plugin_loader.service\n");

        // Negative 2: world/group-writable unit file is rejected.
        fs::set_permissions(&unit_file, fs::Permissions::from_mode(0o664)).unwrap();
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
        fs::set_permissions(&unit_file, fs::Permissions::from_mode(0o644)).unwrap();

        // Negative 3: non-root unit file owner is rejected.
        view.fixture_root_uid = Some(euid().wrapping_add(1));
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
        view.fixture_root_uid = Some(euid());

        // Negative 4: NotFound (missing /exe, not EACCES) never falls back to cgroup.
        view.denied_exe_pids = vec![2065, 2014];
        fs::remove_file(f.proc_root.join("2144/exe")).unwrap();
        assert_eq!(check(&view), Err(VerifyError::WrongOwner.at("launcher_image")));
    }

    #[test]
    fn w21_odin3_python314_forkserver_4layer_eacces_chain_passes_and_rejects_bad_tail() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let loader_bin = fs::canonicalize(f.plugin_dir.parent().unwrap().parent().unwrap().join("services/PluginLoader")).unwrap();
        let loader_str = loader_bin.display().to_string();
        // Exact Python 3.14 + PyInstaller PluginLoader forkserver cmdline captured on Odin 3:
        // 2192 (FEX backend, uid=1000) -> 2144 (Wine Cellar main.py, uid=1000, EACCES)
        // -> 2106 (PluginLoader forkserver, uid=0, EACCES) -> 2065 (Decky Loader, uid=0, EACCES)
        let py314_fork = format!(
            "{loader_str}\0-B\0-S\0-I\0-c\0import sys; from multiprocessing.forkserver import main; main(10, 12, ['__main__'], sys_argv=sys.argv[1:], **{{'sys_path': ['/tmp/_MEI/base_library.zip'], 'main_path': '/tmp/_MEI/main.py', 'authkey_r': 14}})\0{loader_str}\0"
        );
        f.cmdline(2106, &py314_fork);
        let unit_file = f._tmp.path().join("plugin_loader.service");
        fs::write(&unit_file, format!("[Service]\nExecStart={loader_str}\n")).unwrap();
        fs::set_permissions(&unit_file, fs::Permissions::from_mode(0o644)).unwrap();
        for pid in [2192, 2144, 2106, 2065, 2014] {
            f.write(&format!("{pid}/cgroup"), "0::/system.slice/plugin_loader.service\n");
        }
        let check = |view: &ProcView| super::verify(view, &declaration(), &alias, &f.backend_path, None);
        let mut view = ProcView::at(f.proc_root.clone());
        view.systemd_unit_paths = vec![unit_file];
        view.denied_exe_pids = vec![2144, 2106, 2065, 2014];
        assert!(check(&view).is_ok(), "Odin3 4-layer Python 3.14 forkserver EACCES chain must pass");

        // Arbitrary trailing argument (not matching argv0) must still be rejected.
        let bad_tail = format!(
            "{loader_str}\0-B\0-S\0-I\0-c\0import sys; from multiprocessing.forkserver import main; main(10, 12)\0/tmp/evil\0"
        );
        f.cmdline(2106, &bad_tail);
        assert_eq!(check(&view), Err(VerifyError::NotLoaderOwned.at("loader_ancestry")));
    }

    #[test]
    fn root_eacces_needs_independent_image_proof() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        assert!(odin_denied(&f, &alias, &[]).is_ok());
        // Both root process labels and the canonical path still match. They
        // do not constitute independent evidence when neither image is visible.
        assert_eq!(odin_denied(&f, &alias, &[2065, 2014]), Err(VerifyError::NotLoaderOwned));
    }

    #[test]
    fn nonroot_loader_name_and_exact_path_are_not_authority() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        f.process_opaque(2065, 2014, "PluginLoader", 1001);
        let path = f._tmp.path().join("home/armada/homebrew/services/PluginLoader");
        f.cmdline(2065, &format!("{}\0", path.display()));
        assert_eq!(odin_denied(&f, &alias, &[2065]), Err(VerifyError::NotLoaderOwned));
        f.process_opaque(2065, 2014, "PluginLoader", 0);
        f.write("2065/status", "Uid:\t0\t0\t0\t1001\n");
        assert_eq!(odin_denied(&f, &alias, &[2065]), Err(VerifyError::NotLoaderOwned));
    }

    #[test]
    fn unrelated_root_command_is_not_a_loader_on_eacces() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        f.process_opaque(2065, 2014, "bash", 0);
        f.cmdline(2065, "/usr/bin/bash\0");
        assert_eq!(odin_denied(&f, &alias, &[2065]), Err(VerifyError::NotLoaderOwned));
    }

    #[test]
    fn launcher_eacces_never_uses_its_ancestors_proof() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        assert_eq!(odin_denied(&f, &alias, &[2144]), Err(VerifyError::WrongOwner));
        f.process_opaque(2144, 2106, "Wine Cellar", euid());
        assert_eq!(odin_denied(&f, &alias, &[2144]), Err(VerifyError::WrongOwner));
    }

    #[test]
    fn root_multiprocessing_helpers_are_never_anchors() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        for (module, entry) in ROOT_HELPERS {
            f.cmdline(2106, &format!("/usr/bin/python3\0-c\0  from {module} import {entry}; {entry}(3, 4)\0"));
            assert!(odin_denied(&f, &alias, &[2106]).is_ok());
            f.cmdline(2065, &format!("Decky Loader v3.3.1\0-m\0{module}\0"));
            assert!(odin_denied(&f, &alias, &[2106, 2065]).is_ok());
            f.cmdline(2014, &format!("Decky Loader v3.3.1\0-m\0{module}\0"));
            assert_eq!(odin_denied(&f, &alias, &[2106, 2065, 2014]), Err(VerifyError::NotLoaderOwned));
            f.cmdline(2014, &format!("{}\0", f._tmp.path().join("home/armada/homebrew/services/PluginLoader").display()));
            f.cmdline(2065, "Decky Loader v3.3.1\0");
        }
    }

    #[test]
    fn pinned_service_rejects_replacement_and_writable_images() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let view = ProcView::at(f.proc_root.clone());
        let service = LoaderService::open(&view, &f.plugin_dir, None).unwrap();
        assert!(service.matches_pid(&view, 2065));
        fs::rename(&service.path, service.path.with_extension("old")).unwrap();
        fs::write(&service.path, b"replacement").unwrap();
        assert!(!service.matches_pid(&view, 2065));
        fs::set_permissions(&service.path, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(LoaderService::open(&view, &f.plugin_dir, None).is_none());
        assert!(verify_odin(&f, &alias).is_err());
    }

    #[test]
    fn reused_proc_directory_with_identical_stat_invalidates_the_identity() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let first = verify_odin(&f, &alias).unwrap();
        let original = f.proc_root.join("2106");
        let old = f._tmp.path().join("retired-helper");
        fs::rename(&original, &old).unwrap();
        fs::create_dir(&original).unwrap();
        for name in ["stat", "status", "cmdline"] {
            fs::copy(old.join(name), original.join(name)).unwrap();
        }
        assert_eq!(verify(&ProcView::at(f.proc_root.clone()), &declaration(), &alias,
            &f.backend_path, Some(&first)), Err(VerifyError::Changed));
    }

    #[test]
    fn fex_wrapper_guest_shape_accepts_identical_alias_not_extras() {
        let f = Fixture::new();
        let alias = odin_forkserver_tree(&f);
        let view = ProcView::at(f.proc_root.clone());
        let p = process(&view, 2192).unwrap();
        let good = |raw: &str| {
            f.cmdline(2192, raw);
            fex_wrapper(&view, &p, "Wine Cellar", &f.plugin_dir, &f.backend_path)
        };
        let g = f.backend_path.display();
        let a = alias.join("bin/backend");
        assert!(good(&format!("/usr/bin/FEX\0{g}\0")));
        assert!(good(&format!("/usr/bin/FEX\0{g}\0{}\0", a.display())));
        assert!(!good(&format!("/usr/bin/FEX\0{g}\0{}\0", alias.join("main.py").display())));
        assert!(!good(&format!("/usr/bin/FEX\0{g}\0{g}\0tail\0")));
        assert!(!good(&format!("/usr/bin/FEX\0{g}\0\0")));
    }

    #[test]
    fn multiple_or_missing_socket_holders_fail_closed() {
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        // A second same-user process also holds the listener inode.
        f.process(3000, 0, "other", None);
        f.hold(3000, 4242);
        assert_eq!(verify_default(&f), Err(VerifyError::Ambiguous));

        // Listener exists but no holder can be found.
        let f = Fixture::new();
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), 999)]);
        f.tcp6(&[]);
        assert_eq!(verify_default(&f), Err(VerifyError::NotRunning));
    }

    #[test]
    fn plugin_environment_must_name_the_verified_plugin_and_directory() {
        let f = Fixture::new();
        f.default_tree("Other Plugin", &f.plugin_dir, "PluginLoader");
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        let f = Fixture::new();
        let other = f.plugin_dir.with_file_name("other-dir");
        fs::create_dir_all(&other).unwrap();
        f.default_tree("Wine Cellar", &other, "PluginLoader");
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // P without the Loader-injected plugin environment: reject.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.process(2000, 1500, "backend", None);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // Unreadable P environment also fails closed.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        fs::remove_file(f.proc_root.join("2000/environ")).unwrap();
        assert_eq!(verify_default(&f), Err(VerifyError::Unreadable));

        // Q's cmdline must prove `<plugin_dir>/main.py`; a forged sibling
        // process with the right environment but another argv is rejected.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.cmdline(1500, "python3\0-p\0/other/plugin/main.py\0");
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // If Q's environment is readable (dumpable installs), it must agree.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.process(1500, 1000, "Wine Cellar", Some(&[("DECKY_PLUGIN_NAME", "Other Plugin"), ("DECKY_PLUGIN_DIR", "/tmp/other")]));
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));
    }

    #[test]
    fn ancestry_must_reach_a_loader_process() {
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "bash");
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));

        // A second backend listener process with the same plugin env but a
        // non-Loader parent is still not accepted.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        // Add an unrelated plugin process chain with the same plugin env but
        // no Loader ancestor, holding another socket? The listener holder is
        // unique (2000), so this only proves child-chain logic from P.
        f.process(3000, 0, "bash", Some(&[("DECKY_PLUGIN_NAME", "Wine Cellar"), ("DECKY_PLUGIN_DIR", f.plugin_dir.to_str().unwrap())]));
        assert!(verify_default(&f).is_ok());
    }

    #[test]
    fn inherited_environment_on_the_backend_or_another_plugin_chain_is_not_enough() {
        // A sibling plugin process (Decky Clash) with a fake Wine Cellar
        // environment on P, and a process that merely runs the real backend
        // binary, is rejected: Q's cmdline/comm prove it is not Wine Cellar.
        let f = Fixture::new();
        let inode = 4242;
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), inode)]);
        f.tcp6(&[]);
        let env = [("DECKY_PLUGIN_NAME", "Wine Cellar"), ("DECKY_PLUGIN_DIR", f.plugin_dir.to_str().unwrap())];
        f.process(2000, 1500, "backend", Some(env.as_slice()));
        f.cmdline(2000, &format!("/usr/bin/FEX\0{}\0{}\0", f.backend_path.display(), f.backend_path.display()));
        f.runs_exe(2000, Path::new("/usr/bin/FEX"));
        f.process_opaque(1500, 1000, "Decky Clash ARM", euid());
        f.cmdline(1500, "Decky Clash ARM64 (/var/home/armada/homebrew/plugins/Decky Clash ARM64/main.py)\0");
        f.process_opaque(1000, 0, "PluginLoader", 0);
        f.cmdline(1000, "/var/home/armada/homebrew/services/PluginLoader\0");
        f.hold(2000, inode);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // P with the matching environment directly under the root Loader and
        // no plugin process Q above it: reject (P's own env is not Q).
        let f = Fixture::new();
        f.tcp(&[("0100007F", TCP_PORT_HEX, euid(), inode)]);
        f.tcp6(&[]);
        f.process(2000, 1000, "backend", Some(env.as_slice()));
        f.cmdline(2000, &format!("/usr/bin/FEX\0{}\0", f.backend_path.display()));
        f.runs_exe(2000, Path::new("/usr/bin/FEX"));
        f.process_opaque(1000, 0, "PluginLoader", 0);
        f.cmdline(1000, "/var/home/armada/homebrew/services/PluginLoader\0");
        f.hold(2000, inode);
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));

        // P -> Q (Wine Cellar main.py) -> fake same-euid "Loader" with Loader
        // comm/cmdline: the Loader must be root, so this fails closed.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        let fake_loader_uid = if euid() == 0 { 1 } else { euid() };
        f.process_opaque(1000, 0, "PluginLoader", fake_loader_uid);
        f.cmdline(1000, "/var/home/armada/homebrew/services/PluginLoader\0");
        assert_eq!(verify_default(&f), Err(VerifyError::NotLoaderOwned));

        // Q that runs another plugin's main.py with a matching plugin name is
        // still rejected by the main.py path proof.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.cmdline(1500, "Wine Cellar (/var/home/armada/homebrew/plugins/other/main.py)\0");
        assert_eq!(verify_default(&f), Err(VerifyError::WrongOwner));
    }

    #[test]
    fn process_image_must_reference_the_installed_backend_path() {
        // Real FEX shape (default_tree): exe=/usr/bin/FEX, cmdline and maps
        // both name `bin/backend`.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        assert!(verify_default(&f).is_ok());

        // exe alone (native launch, not FEX): cmdline/maps do not name it.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        fs::remove_file(f.proc_root.join("2000/exe")).unwrap();
        f.runs_exe(2000, &f.backend_path);
        f.cmdline(2000, "/usr/bin/FEX\0--\0");
        f.write("2000/maps", "7f000000-7f001000 r-xp 00000000 08:01 12345 /usr/lib/libc.so.6\n");
        assert!(verify_default(&f).is_ok());

        // cmdline alone (exe is the FEX interpreter; maps hidden).
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.write("2000/maps", "7f000000-7f001000 r-xp 00000000 08:01 12345 /usr/lib/libc.so.6\n");
        assert!(verify_default(&f).is_ok());

        // Maps can prove the guest when cmdline is unreadable, but do not
        // override a readable invocation with unexpected arguments.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.cmdline(2000, "/usr/bin/FEX\0--\0");
        assert_eq!(verify_default(&f), Err(VerifyError::ContentUnverified));
        fs::remove_file(f.proc_root.join("2000/cmdline")).unwrap();
        assert!(verify_default(&f).is_ok());

        // No proof that P runs the installed backend path: reject.
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        f.cmdline(2000, "/usr/bin/FEX\0--\0");
        f.write("2000/maps", "7f000000-7f001000 r-xp 00000000 08:01 12345 /usr/lib/libc.so.6\n");
        assert_eq!(verify_default(&f), Err(VerifyError::ContentUnverified));
    }

    #[test]
    fn reverify_detects_a_changed_listener_or_holder() {
        let f = Fixture::new();
        f.default_tree("Wine Cellar", &f.plugin_dir, "PluginLoader");
        let first = verify_default(&f).unwrap();
        assert_eq!(
            verify(
                &ProcView::at(f.proc_root.clone()),
                &declaration(),
                &f.plugin_dir,
                &f.backend_path,
                Some(&first)
            ),
            Ok(first.clone())
        );

        let changed = BackendIdentity { inode: 7777, ..first.clone() };
        assert_eq!(
            verify(
                &ProcView::at(f.proc_root.clone()),
                &declaration(),
                &f.plugin_dir,
                &f.backend_path,
                Some(&changed)
            ),
            Err(VerifyError::Changed)
        );
        let changed_pid = BackendIdentity { pid: 2001, ..first.clone() };
        assert_eq!(
            verify(
                &ProcView::at(f.proc_root.clone()),
                &declaration(),
                &f.plugin_dir,
                &f.backend_path,
                Some(&changed_pid)
            ),
            Err(VerifyError::Changed)
        );
    }

    #[test]
    fn post_connect_peer_check_verifies_established_socket_owner() {
        let local_port: u16 = 54321; // 0xD431
        let target_port: u16 = 8887; // 0x22B7
        let local_hex = format!("{local_port:04X}");
        let target_hex = format!("{target_port:04X}");

        let f = Fixture::new();
        // Include listener, client-side established socket, and server-side
        // established socket; only the server-side established socket inode
        // (9002) belongs to the expected backend pid 2000.
        f.tcp_raw(&[
            ("0100007F", &target_hex, "00000000", "0000", "0A", euid(), 4242),
            ("0100007F", &local_hex, "0100007F", &target_hex, "01", euid(), 9001),
            ("0100007F", &target_hex, "0100007F", &local_hex, "01", euid(), 9002),
        ]);
        f.hold_fd(2000, 7, 4242);
        f.hold_fd(2000, 8, 9002);
        let view = ProcView::at(f.proc_root.clone());
        assert_eq!(verify_connected_peer_with(&view, local_port, target_port, 2000), Ok(()));

        // Expected pid does not hold the established socket (another pid hijacked it).
        f.hold_fd(3000, 8, 9002);
        assert_eq!(
            verify_connected_peer_with(&view, local_port, target_port, 2001),
            Err(VerifyError::WrongOwner)
        );
        // Existing pid with only the listener fd (not the accepted fd) is rejected.
        f.hold_fd(2002, 7, 4242);
        assert_eq!(
            verify_connected_peer_with(&view, local_port, target_port, 2002),
            Err(VerifyError::WrongOwner)
        );

        // Established socket owned by another uid is rejected.
        let f_uid = Fixture::new();
        f_uid.tcp_raw(&[(
            "0100007F",
            &target_hex,
            "0100007F",
            &local_hex,
            "01",
            euid().wrapping_add(1),
            9002,
        )]);
        f_uid.hold_fd(2000, 8, 9002);
        assert_eq!(
            verify_connected_peer_with(&ProcView::at(f_uid.proc_root.clone()), local_port, target_port, 2000),
            Err(VerifyError::WrongOwner)
        );

        // Non-ESTABLISHED state (e.g. SYN_RECV 03 or LISTEN 0A) does not match.
        let f_state = Fixture::new();
        f_state.tcp_raw(&[(
            "0100007F",
            &target_hex,
            "0100007F",
            &local_hex,
            "03",
            euid(),
            9002,
        )]);
        f_state.hold_fd(2000, 8, 9002);
        assert_eq!(
            verify_connected_peer_with(&ProcView::at(f_state.proc_root.clone()), local_port, target_port, 2000),
            Err(VerifyError::NotRunning)
        );

        // Missing/unreadable /proc/net/tcp fails closed.
        let f_empty = Fixture::new();
        assert_eq!(
            verify_connected_peer_with(&ProcView::at(f_empty.proc_root.clone()), local_port, target_port, 2000),
            Err(VerifyError::Unreadable)
        );

        // Zero or self-connect ports are rejected.
        assert_eq!(
            verify_connected_peer_with(&view, 0, target_port, 2000),
            Err(VerifyError::Ambiguous)
        );
        assert_eq!(
            verify_connected_peer_with(&view, target_port, target_port, 2000),
            Err(VerifyError::Ambiguous)
        );
    }
}
