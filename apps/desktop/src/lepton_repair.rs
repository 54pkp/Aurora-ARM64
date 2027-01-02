//! Offline, explicit entry point only. No StartupFlags, IPC, Steam login, updater or GUI.
use std::ffi::OsString;

const CMD: &str = "--repair-lepton-rootfs";
const USAGE: &str = "usage: aurora --repair-lepton-rootfs [--apply --confirm-app=3029110]";

fn mode(args: &[OsString]) -> Option<Result<bool, &'static str>> {
    if !args.iter().any(|s| {
        let b = s.as_encoded_bytes();
        b.starts_with(CMD.as_bytes()) || b.starts_with(b"--confirm-app=")
    }) {
        return None;
    }
    Some(match args {
        [cmd] if cmd == CMD => Ok(false),
        [cmd, apply, confirm]
            if cmd == CMD && apply == "--apply" && confirm == "--confirm-app=3029110" =>
        {
            Ok(true)
        }
        _ => Err(USAGE),
    })
}

// Existing executable inode only; no lockfile or production configuration. A
// GUI/helper from this installed ELF cannot enter startup during maintenance.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn executable_lease(maintenance: bool) -> std::io::Result<std::fs::File> {
    let file = std::fs::File::open("/proc/self/exe")?;
    inode_lease(file, maintenance)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn inode_lease(file: std::fs::File, maintenance: bool) -> std::io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let op = if maintenance {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: file remains live until the lease drops. flock does not take ownership.
    if unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

pub(super) fn entry(args: &[OsString]) -> Option<i32> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let run = arm::run;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let run = |_| Err("requires Linux ARM64".into());

    entry_with(
        args,
        run,
        |line| println!("{line}"),
        |line| eprintln!("{line}"),
    )
}

// Keep argument, output and exit-status behavior testable without running the
// Linux maintenance backend or touching a Steam installation.
fn entry_with(
    args: &[OsString],
    run: impl FnOnce(bool) -> Result<(usize, usize, usize), String>,
    mut stdout: impl FnMut(std::fmt::Arguments<'_>),
    mut stderr: impl FnMut(std::fmt::Arguments<'_>),
) -> Option<i32> {
    let apply = match mode(args)? {
        Ok(apply) => apply,
        Err(err) => {
            stderr(format_args!("{err}"));
            return Some(2);
        }
    };
    Some(match run(apply) {
        Ok((existing, added, missing)) => {
            stdout(format_args!(
                "lepton app=3029110 mode={} existing={existing} added={added} missing={missing}",
                if apply { "apply" } else { "check" }
            ));
            if missing == 0 {
                0
            } else {
                stderr(format_args!("Lepton repair check found missing links in the reviewed installation. The read-only check did not apply a repair."));
                3
            }
        }
        Err(err) => {
            stderr(format_args!("Lepton maintenance refused or failed: {err}"));
            1
        }
    })
}

// Both platform adapters retain their acquired guard through every fallible
// preparation/repair step. Keep the orchestration testable without opening
// a real executable, abstract socket, library, or container.
// Returning Err drops a guard acquired by this invocation, not another owner.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn prepare_under_guard<G, P, E>(
    acquire: impl FnOnce() -> Result<G, E>,
    prepare: impl FnOnce() -> Result<P, E>,
) -> Result<(P, G), E> {
    let guard = acquire()?;
    let prepared = prepare()?;
    Ok((prepared, guard))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn run_with_maintenance_leases<L, P, G>(
    apply: bool,
    acquire_executable: impl FnOnce(bool) -> std::io::Result<L>,
    preflight: impl FnOnce(bool) -> std::io::Result<(P, P, G)>,
    repair: impl FnOnce(&P, &P, bool) -> Result<(usize, usize, usize), String>,
) -> Result<(usize, usize, usize), String> {
    let _executable = acquire_executable(true)
        .map_err(|e| format!("executable lease unavailable: {e}"))?;
    let (root, lib, _guard) = preflight(apply).map_err(|e| format!("preflight: {e}"))?;
    repair(&root, &lib, apply).map_err(|e| format!("library: {e}"))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod arm {
    use std::collections::BTreeSet;
    use std::ffi::{CStr, OsStr};
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::net::{SocketAddr, UnixListener};
    use std::path::{Component, Path, PathBuf};

    const ACF: &str = "appmanifest_3029110.acf";

    fn invalid(reason: &'static str) -> io::Error {
        io::Error::other(reason)
    }

    // Never trust HOME/STEAM_ROOT/XDG_* for a command that can mutate a real library.
    fn user() -> io::Result<(u32, PathBuf)> {
        // SAFETY: these getters have no pointer arguments.
        let uid = unsafe { libc::getuid() };
        let status = fs::read_to_string("/proc/self/status")?;
        let ordinary = |key: &str, expected: u32| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .is_some_and(|s| {
                    let fields: Vec<_> = s.split_whitespace().collect();
                    fields.len() == 4 && fields.iter().all(|n| n.parse::<u32>() == Ok(expected))
                })
        };
        // SAFETY: getgid has no arguments.
        let gid = unsafe { libc::getgid() };
        if uid == 0
            || gid == 0
            || !ordinary("Uid:", uid)
            || !ordinary("Gid:", gid)
            || !status
                .lines()
                .find_map(|l| l.strip_prefix("CapEff:"))
                .is_some_and(|s| u64::from_str_radix(s.trim(), 16) == Ok(0))
        {
            return Err(invalid("run as the ordinary unprivileged Steam user"));
        }
        let mut buf = vec![0u8; 65536];
        let mut pw = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found = std::ptr::null_mut();
        // SAFETY: output pointers and buffer remain live until pw_dir is copied.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pw.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        if rc != 0 || found.is_null() {
            return Err(invalid("cannot identify Steam user's home"));
        }
        // SAFETY: successful, non-null getpwuid_r initialized pw.
        let pw = unsafe { pw.assume_init() };
        if pw.pw_uid != uid || pw.pw_dir.is_null() {
            return Err(invalid("invalid user home"));
        }
        // SAFETY: pw_dir is NUL-terminated in the still-live passwd buffer.
        let home = Path::new(OsStr::from_bytes(
            unsafe { CStr::from_ptr(pw.pw_dir) }.to_bytes(),
        ));
        if !home.is_absolute() {
            return Err(invalid("user home is not absolute"));
        }
        let home = fs::canonicalize(home)?;
        if !home.is_dir() || fs::metadata(&home)?.uid() != uid {
            return Err(invalid("user home not owned"));
        }
        Ok((uid, home))
    }

    fn plain_dir(path: &Path) -> io::Result<()> {
        if !fs::symlink_metadata(path)?.is_dir() || fs::canonicalize(path)? != path {
            return Err(invalid("indirect or inaccessible Steam directory"));
        }
        Ok(())
    }

    fn regular(path: &Path, uid: u32) -> io::Result<File> {
        use std::os::fd::AsRawFd;
        // Classify the entry without opening a FIFO or device. A dangling
        // symlink is a conflict, not an absent ACF. Reopen only the pinned file.
        let pin = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)?;
        let m = pin.metadata()?;
        if !m.is_file() || m.uid() != uid || m.mode() & 0o002 != 0 {
            return Err(invalid(
                "unexpected Steam catalog/manifest owner, mode or file type",
            ));
        }
        File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))
    }

    fn catalog(path: &Path, uid: u32) -> io::Result<Vec<PathBuf>> {
        const LIMIT: u64 = 8 << 20;
        let mut s = String::new();
        regular(path, uid)?.take(LIMIT + 1).read_to_string(&mut s)?;
        if s.len() as u64 > LIMIT {
            return Err(invalid("oversize Steam library catalog"));
        }
        parse_catalog(s.trim_start_matches('\u{feff}'))
    }

    fn installed_library(root: &Path, uid: u32) -> io::Result<PathBuf> {
        plain_dir(root)?;
        if fs::metadata(root)?.uid() != uid {
            return Err(invalid("default Steam root not owned"));
        }
        plain_dir(&root.join("depotcache"))?;
        plain_dir(&root.join("steamapps"))?;
        let registered = |source: &Path| -> io::Result<BTreeSet<PathBuf>> {
            let mut roots = BTreeSet::from([root.to_owned()]);
            for p in catalog(source, uid)? {
                roots.insert(fs::canonicalize(&p)?);
            }
            Ok(roots)
        };
        let roots = registered(&root.join("steamapps/libraryfolders.vdf"))?;
        let config = root.join("config");
        match fs::symlink_metadata(&config) {
            Ok(_) => {
                plain_dir(&config)?;
                let mirror = config.join("libraryfolders.vdf");
                match fs::symlink_metadata(&mirror) {
                    Ok(_) if registered(&mirror)? != roots => {
                        return Err(invalid("Steam library catalogs disagree"));
                    }
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let mut result = None;
        for lib in roots {
            let apps = lib.join("steamapps");
            plain_dir(&apps)?;
            let _readable = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&apps)?;
            match regular(&apps.join(ACF), uid) {
                Ok(_) if result.is_some() => {
                    return Err(invalid("multiple libraries claim Lepton 3029110"));
                }
                Ok(_) => result = Some(lib),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        result.ok_or_else(|| invalid("no installed Lepton 3029110 library record; install or resume the current version in Downloads before checking repair"))
    }

    // Per-UID process-lifetime guard. Unlike a lockfile, check mode creates
    // nothing on disk. The client's library lock is authoritative for writers/ACF.
    fn maintenance_guard(uid: u32) -> io::Result<UnixListener> {
        let address = SocketAddr::from_abstract_name(format!("aurora-lepton-rootfs-v1-{uid}"))?;
        UnixListener::bind_addr(&address)
            .map_err(|_| invalid("concurrent maintenance or unavailable guard"))
    }

    use super::process::{active_command, game_scope, host_service};

    fn process_ids(status: &str, label: &str) -> io::Result<[u32; 4]> {
        status
            .lines()
            .find_map(|l| l.strip_prefix(label))
            .and_then(|s| {
                s.split_whitespace()
                    .map(str::parse)
                    .collect::<Result<Vec<_>, _>>()
                    .ok()
            })
            .and_then(|fields| fields.try_into().ok())
            .ok_or_else(|| invalid("could not identify process owner"))
    }

    fn command(path: &Path) -> io::Result<Vec<u8>> {
        let mut args = Vec::new();
        const MAX: u64 = 1 << 20;
        File::open(path.join("cmdline"))?
            .take(MAX + 1)
            .read_to_end(&mut args)?;
        if args.is_empty() || args.len() as u64 > MAX {
            return Err(invalid("cannot exclude active Lepton workload"));
        }
        Ok(args)
    }

    // An SSH session title can be imitated. Only the login session in
    // this maintenance process's actual parent chain qualifies. The proc
    // directory of the candidate remains pinned and is rechecked afterward.
    fn ssh_ancestor(candidate: &str) -> io::Result<bool> {
        let number = |status: &str, key: &str| -> io::Result<u32> {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| invalid("could not establish session parent"))
        };
        let target = number(candidate, "Pid:")?;
        let mut cursor = std::process::id();
        for _ in 0..64 {
            let status = fs::read_to_string(format!("/proc/{cursor}/status"))?;
            cursor = number(&status, "PPid:")?;
            if cursor <= 1 {
                return Ok(false);
            }
            if cursor == target {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn inspect_process(path: &Path, uid: u32, self_exe: &fs::Metadata) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // Pin this proc directory so successive reads cannot cross PID reuse.
        let pid = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}", pid.as_raw_fd()));
        let status = fs::read_to_string(path.join("status"))?;
        let ids = process_ids(&status, "Uid:")?;
        if ids[0] != uid {
            // A rootless container workload may have a subordinate host UID,
            // but belongs to the Steam user's systemd slice. No other user's
            // executable/arguments are examined.
            let cg = fs::read(path.join("cgroup"))?;
            let slice = format!("user-{uid}.slice");
            if cg.split(|&b| b == b'\n').any(|row| {
                game_scope(row)
                    && row
                        .split(|&b| b == b'/')
                        .any(|part| part == slice.as_bytes())
            }) {
                return Err(invalid("a related user container or game scope is active"));
            }
            return Ok(());
        }
        if status
            .lines()
            .find_map(|l| l.strip_prefix("State:"))
            .is_some_and(|s| s.trim_start().starts_with('Z'))
        {
            return Ok(());
        }
        let binary = path.join("exe");
        let executable = fs::metadata(&binary).and_then(|info| {
            if info.ino() == self_exe.ino() && info.dev() == self_exe.dev() {
                return Err(invalid("another Aurora instance is active"));
            }
            fs::read_link(&binary)
        });
        let cgroup = fs::read(path.join("cgroup"))?;
        let args = command(&path)?;
        match executable {
            Ok(exe) if !active_command(exe.as_os_str().as_bytes(), &args, &cgroup) => Ok(()),
            Ok(_) => Err(invalid(
                "Aurora, a game, or a container is active; close it first",
            )),
            // Non-dumpable host services can deny exe access even when owned
            // by this user. Require independent, stable evidence of their role.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
                let groups = process_ids(&status, "Gid:")?;
                let comm = fs::read(path.join("comm"))?;
                let login = matches!(comm.as_slice(), b"sshd-session\n" | b"sshd\n")
                    && ssh_ancestor(&status)?;
                let after = fs::read_to_string(path.join("status"))?;
                if host_service(uid, ids, &comm, &args, &cgroup, login)
                    && process_ids(&after, "Uid:")? == ids
                    && process_ids(&after, "Gid:")? == groups
                    && fs::read(path.join("comm"))? == comm
                    && fs::read(path.join("cgroup"))? == cgroup
                    && command(&path)? == args
                {
                    return Ok(());
                }
                Err(invalid(
                    "cannot exclude a related process with restricted executable access",
                ))
            }
            Err(e) => Err(e),
        }
    }

    fn require_idle(uid: u32) -> io::Result<()> {
        // A restricted proc view cannot establish that host workloads are idle.
        let maps = fs::read_to_string("/proc/self/uid_map")?;
        let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
        let host_proc = mountinfo.lines().any(|line| {
            let Some((left, right)) = line.split_once(" - ") else {
                return false;
            };
            left.split_whitespace().nth(4) == Some("/proc")
                && right.starts_with("proc ")
                && !line
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .any(|v| {
                        v.strip_prefix("hidepid=")
                            .is_some_and(|v| v != "0" && v != "off")
                    })
        });
        if !maps.split_whitespace().eq(["0", "0", "4294967295"]) || !host_proc {
            return Err(invalid("host process visibility not established"));
        }
        let self_exe = fs::metadata("/proc/self/exe")?;
        for dir in fs::read_dir("/proc")? {
            let dir = dir?;
            let Some(pid) = dir.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == std::process::id() {
                continue;
            }
            let path = dir.path();
            if let Err(e) = inspect_process(&path, uid, &self_exe) {
                // A PID disappearing between /proc reads is normal. No other
                // permission, I/O or unknown-state failure is proof of idleness.
                if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
                    && matches!(fs::metadata(&path), Err(gone) if gone.kind() == io::ErrorKind::NotFound)
                {
                    continue;
                }
                return Err(e);
            }
        }
        Ok(())
    }

    fn preflight(apply: bool) -> io::Result<(PathBuf, PathBuf, UnixListener)> {
        if [
            "AURORA_QA_TRANSFER_DIR",
            "AURORA_QA_CLOUD_DIR",
            "AURORA_QA_PRIVATE_PLAY",
        ]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
        {
            return Err(invalid(
                "cannot mix a private QA session with Steam maintenance",
            ));
        }
        let (uid, home) = user()?;
        let ((root, lib), guard) = super::prepare_under_guard(
            || maintenance_guard(uid),
            || {
                let root = home.join(".local/share/Steam");
                let lib = installed_library(&root, uid)?;
                if apply && installed_library(&root, uid)? != lib {
                    return Err(invalid("library selection changed"));
                }
                require_idle(uid)
                    .map_err(|e| io::Error::new(e.kind(), format!("process check: {e}")))?;
                Ok((root, lib))
            },
        )?;
        Ok((root, lib, guard))
    }

    pub(super) fn run(apply: bool) -> Result<(usize, usize, usize), String> {
        super::run_with_maintenance_leases(
            apply,
            super::executable_lease,
            preflight,
            // The backend revalidates app 3029110, installed depot 3029111/GID
            // 5651209366699977846 and trusted manifest under the shared library lock.
            |root, lib, apply| client::download::repair_lepton_rootfs(root, lib, apply)
                .map_err(|e| e.to_string()),
        )
    }

    // Use the workspace parser; unlike the GUI scanner, do not silently skip
    // a malformed entry, a missing mount, or a second claim for the same app.
    fn parse_catalog(s: &str) -> io::Result<Vec<PathBuf>> {
        if s.contains('\0') || s.contains("[$") {
            return Err(invalid("unsupported conditional or NUL in library catalog"));
        }
        let doc = client::download::parse_lepton_library_catalog(s)
            .map_err(|_| invalid("invalid Steam library catalog"))?;
        let mut top = doc.iter();
        let obj = match (top.next(), top.next()) {
            (Some((k, v)), None) if k.eq_ignore_ascii_case("libraryfolders") => v.as_obj(),
            _ => None,
        }
        .ok_or_else(|| invalid("missing or ambiguous library catalog"))?;
        let mut paths = Vec::new();
        let mut indices = BTreeSet::new();
        for (key, value) in obj.iter() {
            if key.eq_ignore_ascii_case("TimeNextStatsReport")
                || key.eq_ignore_ascii_case("ContentStatsID")
            {
                if value.as_str().is_none() {
                    return Err(invalid("invalid legacy catalog metadata"));
                }
                continue;
            }
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_digit())
                || !key.parse::<u32>().is_ok_and(|index| indices.insert(index))
            {
                return Err(invalid("unknown or duplicate library index"));
            }
            let raw = if let Some(legacy) = value.as_str() {
                legacy
            } else {
                let mut values = value
                    .as_obj()
                    .ok_or_else(|| invalid("invalid library entry"))?
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("path"));
                match (values.next(), values.next()) {
                    (Some((_, v)), None) => v.as_str(),
                    _ => None,
                }
                .ok_or_else(|| invalid("missing or ambiguous registered path"))?
            };
            let path = Path::new(raw);
            if raw.chars().any(char::is_control)
                || !path.is_absolute()
                || path.components().any(|c| c == Component::ParentDir)
            {
                return Err(invalid("invalid registered library path"));
            }
            paths.push(path.to_owned());
        }
        if paths.is_empty() {
            return Err(invalid("empty Steam catalog"));
        }
        Ok(paths)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn pinned_process_rejects_same_inode_or_missing_exe() {
            use std::os::unix::fs::symlink;
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let own = fs::metadata("/proc/self/exe").unwrap();
            fs::write(dir.join("status"), "Uid:\t1000 1000 1000 1000\nState:\tS\n").unwrap();
            fs::write(dir.join("comm"), "helper\n").unwrap();
            fs::write(dir.join("cgroup"), "0::/system.slice/host.service\n").unwrap();
            fs::write(dir.join("cmdline"), b"helper\0").unwrap();
            let inspect = || inspect_process(dir, 1000, &own);
            assert_eq!(inspect().unwrap_err().raw_os_error(), Some(libc::ENOENT));
            symlink("/proc/self/exe", dir.join("exe")).unwrap();
            assert!(
                inspect()
                    .unwrap_err()
                    .to_string()
                    .contains("another Aurora")
            );
            fs::rename(dir.join("exe"), dir.join("previous")).unwrap();
            symlink(dir.join("comm"), dir.join("exe")).unwrap();
            assert!(inspect().is_ok());
            fs::write(dir.join("cmdline"), b"lepton\0").unwrap();
            assert!(inspect().is_err());
        }

        #[test]
        fn complete_inventory_or_refusal() {
            let s = r#""libraryfolders" { "0" { "path" "/home/a/.local/share/Steam" "apps" { "3029110" "10" } } "1" "/mnt/games" }"#;
            assert_eq!(
                parse_catalog(s).unwrap(),
                [
                    PathBuf::from("/home/a/.local/share/Steam"),
                    PathBuf::from("/mnt/games")
                ]
            );
            for bad in [
                r#""libraryfolders" { "0" { } }"#,
                r#""libraryfolders" { "1" "/a" "1" "/b" }"#,
                r#""libraryfolders" { "1" { "path" "/a" "PATH" "/b" } }"#,
                r#""libraryfolders" { "1" "/a" } "x""#,
                r#""libraryfolders" { "1" { "path" "/a" "#,
            ] {
                assert!(parse_catalog(bad).is_err());
            }
        }
        #[test]
        fn cannot_hide_an_unmounted_or_second_install() {
            let temp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(temp.path()).unwrap().join("default");
            let extra = temp.path().join("extra");
            fs::create_dir_all(root.join("steamapps")).unwrap();
            fs::create_dir_all(root.join("depotcache")).unwrap();
            let uid = fs::metadata(&root).unwrap().uid();
            let vdf = format!(
                r#""libraryfolders" {{ "0" {{ "path" "{}" }} "1" "{}" }}"#,
                root.display(),
                extra.display()
            );
            fs::write(root.join("steamapps/libraryfolders.vdf"), vdf).unwrap();
            fs::write(root.join("steamapps").join(ACF), "fixture").unwrap();
            assert!(installed_library(&root, uid).is_err());
            fs::create_dir_all(extra.join("steamapps")).unwrap();
            assert_eq!(installed_library(&root, uid).unwrap(), root);
            fs::write(extra.join("steamapps").join(ACF), "fixture").unwrap();
            assert!(installed_library(&root, uid).is_err());
        }
        #[test]
        fn shared_and_exclusive_inode_leases_do_not_overlap() {
            let file = tempfile::NamedTempFile::new().unwrap();
            let open = || File::open(file.path()).unwrap();
            let first = super::super::inode_lease(open(), false).unwrap();
            let second = super::super::inode_lease(open(), false).unwrap();
            assert!(super::super::inode_lease(open(), true).is_err());
            drop((first, second));
            let writer = super::super::inode_lease(open(), true).unwrap();
            assert!(super::super::inode_lease(open(), false).is_err());
            assert!(super::super::inode_lease(open(), true).is_err());
            drop(writer);
            assert!(super::super::inode_lease(open(), false).is_ok());
        }
        #[test]
        fn related_processes_not_only_tool_appid() {
            assert!(active_command(b"/tmp/aurora.wave127", b"", b""));
            assert!(active_command(
                b"/bin/sh",
                b"sh\0/path/lepton-armada/lepton\0",
                b""
            ));
            assert!(active_command(
                b"/bin/game",
                b"",
                b"0::/user.slice/app-aurora-game12345-owner.scope"
            ));
            assert!(active_command(b"/bin/init", b"", b"0::/libpod-1234.scope"));
            assert!(!active_command(
                b"/bin/shell",
                b"shell\0unrelated lepton notes\0",
                b"0::/user.slice"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn invoke(args: &[&str]) -> Option<Result<bool, &'static str>> {
        mode(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }
    #[test]
    fn explicit_maintenance_only() {
        assert_eq!(invoke(&[]), None);
        assert_eq!(invoke(&["--odin-default-zh-cn"]), None);
        assert_eq!(invoke(&[CMD]), Some(Ok(false)));
        assert_eq!(
            invoke(&[CMD, "--apply", "--confirm-app=3029110"]),
            Some(Ok(true))
        );
        for args in [
            vec!["--confirm-app=3029110"],
            vec![CMD, "--apply"],
            vec![CMD, "--confirm-app=3029110"],
            vec![CMD, "--apply", "--confirm-app=3029111"],
            vec!["--other", CMD],
            vec![CMD, "--apply", "--confirm-app=3029110", "--library=/tmp"],
            vec!["--repair-lepton-rootfs=/tmp"],
            vec![CMD, CMD],
        ] {
            assert!(matches!(invoke(&args), Some(Err(_))));
        }
    }

    fn run_check(
        args: &[&str],
        run: impl FnOnce(bool) -> Result<(usize, usize, usize), String>,
    ) -> (Option<i32>, Vec<String>, Vec<String>) {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = entry_with(
            &args,
            run,
            |line| stdout.push(line.to_string()),
            |line| stderr.push(line.to_string()),
        );
        (code, stdout, stderr)
    }

    #[test]
    fn w53_lepton_check_retry_uses_only_current_read_only_result() {
        for failure in [
            "preflight: process check: operation interrupted",
            "library: Lepton installation is not complete. Check Downloads for the current transfer or an interrupted install before repairing.",
            "library: Lepton rootfs identity or link plan changed; no automatic cleanup.",
        ] {
            let (code, stdout, stderr) = run_check(&[CMD], |apply| {
                assert!(!apply, "a check must never apply a repair");
                Err(failure.into())
            });
            assert_eq!(code, Some(1));
            assert!(
                stdout.is_empty(),
                "a refusal must not print readiness counts"
            );
            assert_eq!(
                stderr,
                [format!("Lepton maintenance refused or failed: {failure}")]
            );

            let (code, stdout, stderr) = run_check(&[CMD], |apply| {
                assert!(!apply, "retry must also be read-only");
                Ok((2, 0, 1))
            });
            assert_eq!(code, Some(3));
            assert_eq!(
                stdout,
                ["lepton app=3029110 mode=check existing=2 added=0 missing=1"]
            );
            assert_eq!(
                stderr,
                ["Lepton repair check found missing links in the reviewed installation. The read-only check did not apply a repair."]
            );
        }
        let (code, stdout, stderr) = run_check(&[CMD], |apply| {
            assert!(!apply, "a ready check still must be read-only");
            Ok((3, 0, 0))
        });
        assert_eq!(code, Some(0));
        assert_eq!(
            stdout,
            ["lepton app=3029110 mode=check existing=3 added=0 missing=0"]
        );
        assert!(
            stderr.is_empty(),
            "no stale failure survives a successful check"
        );
    }

    // Only a synthetic lease boundary: no real inode, socket, process list,
    // container, filesystem, service, user account, or network is contacted.
    struct FixtureLease<'a>(&'a std::cell::Cell<bool>);
    impl Drop for FixtureLease<'_> {
        fn drop(&mut self) { self.0.set(false); }
    }
    fn fixture_lease(flag: &std::cell::Cell<bool>) -> std::io::Result<FixtureLease<'_>> {
        if flag.replace(true) {
            return Err(std::io::Error::other("fixture lease occupied"));
        }
        Ok(FixtureLease(flag))
    }

    #[test]
    fn m50p_lepton_prepare_failure_and_concurrent_reentry_release_only_owned_leases() {
        use std::cell::Cell;
        use std::io;
        let exe = Cell::new(false);
        let guard = Cell::new(false);
        let helper = Cell::new(true);
        let preparations = Cell::new(0);
        let backend_calls = Cell::new(0);

        let run = |apply: bool| run_with_maintenance_leases(
            apply,
            |exclusive| {
                assert!(exclusive);
                fixture_lease(&exe)
            },
            |actual_apply| {
                assert_eq!(actual_apply, apply);
                preparations.set(preparations.get() + 1);
                let (paths, lease) = prepare_under_guard(
                    || fixture_lease(&guard),
                    || {
                        assert!(exe.get() && guard.get());
                        // Launcher is gone, but the real classifier still
                        // recognises the surviving rootless network helper.
                        if helper.get() && process::active_command(
                            b"/usr/bin/pasta.avx2 (deleted)", b"pasta.avx2\0", b"",
                        ) {
                            return Err(io::Error::other("process check: related rootless helper active"));
                        }
                        Ok(("root-fixture", "library-fixture"))
                    },
                )?;
                Ok((paths.0, paths.1, lease))
            },
            |root, library, actual_apply| {
                assert_eq!((*root, *library, actual_apply), ("root-fixture", "library-fixture", apply));
                assert!(exe.get() && guard.get(), "both leases must live through repair");
                backend_calls.set(backend_calls.get() + 1);
                // A nested invocation happens while this call owns both guards.
                // It must stop at the exclusive executable lease, not preflight.
                let denied = run_with_maintenance_leases(
                    true,
                    |exclusive| { assert!(exclusive); fixture_lease(&exe) },
                    |_| -> io::Result<(&str, &str, FixtureLease<'_>)> {
                        panic!("reentrant maintenance must not enter preflight")
                    },
                    |_, _, _| panic!("reentrant maintenance must not enter repair"),
                ).unwrap_err();
                assert!(denied.starts_with("executable lease unavailable:"));
                assert!(exe.get() && guard.get(), "denial may not release an existing owner's leases");
                Ok((3, 0, 0))
            },
        );
        let (code, stdout, stderr) = run_check(&[CMD], run);
        assert_eq!(code, Some(1));
        assert!(stdout.is_empty() && stderr[0].contains("related rootless helper active"));
        assert_eq!((preparations.get(), backend_calls.get()), (1, 0));
        assert!(!exe.get() && !guard.get(), "a failed preparation drops both acquired leases");

        helper.set(false);
        let occupied = fixture_lease(&guard).unwrap();
        let (code, stdout, stderr) = run_check(&[CMD], run);
        assert_eq!(code, Some(1));
        assert!(stdout.is_empty() && stderr[0].contains("fixture lease occupied"));
        assert!(!exe.get() && guard.get(), "only the newly acquired executable lease is released");
        assert_eq!(backend_calls.get(), 0);
        drop(occupied);
        let (code, stdout, stderr) = run_check(&[CMD], run);
        assert_eq!(code, Some(0));
        assert_eq!(stdout, ["lepton app=3029110 mode=check existing=3 added=0 missing=0"]);
        assert!(stderr.is_empty());
        assert_eq!((preparations.get(), backend_calls.get()), (3, 1));
        assert!(!exe.get() && !guard.get());
    }

    #[test]
    fn m50p_lepton_cancel_and_ready_repeat_use_fresh_confirmed_request() {
        use std::cell::Cell;
        let exe = Cell::new(false);
        let guard = Cell::new(false);
        let canceled = Cell::new(true);
        let calls = Cell::new(0);
        let run = |apply: bool| run_with_maintenance_leases(
            apply,
            |exclusive| { assert!(exclusive); fixture_lease(&exe) },
            |_| {
                let ((root, lib), lease) = prepare_under_guard(
                    || fixture_lease(&guard),
                    || Ok::<_, std::io::Error>(("root-fixture", "library-fixture")),
                )?;
                Ok((root, lib, lease))
            },
            |_, _, actual_apply| {
                assert!(exe.get() && guard.get());
                assert_eq!(actual_apply, apply);
                calls.set(calls.get() + 1);
                if canceled.replace(false) {
                    Err("fixture canceled before readiness".into())
                } else { Ok((3, 0, 0)) }
            },
        );
        let (code, stdout, stderr) = run_check(&[CMD, "--apply", "--confirm-app=3029110"], run);
        assert_eq!(code, Some(1));
        assert!(stdout.is_empty() && stderr[0].contains("fixture canceled before readiness"));
        assert!(!exe.get() && !guard.get());
        let (code, stdout, stderr) = run_check(&[CMD, "--apply"], run);
        assert_eq!((code, calls.get()), (Some(2), 1));
        assert!(stdout.is_empty() && stderr == [USAGE]);
        assert!(!exe.get() && !guard.get());
        for _ in 0..2 {
            let (code, stdout, stderr) = run_check(&[CMD, "--apply", "--confirm-app=3029110"], run);
            assert_eq!(code, Some(0));
            assert_eq!(stdout, ["lepton app=3029110 mode=apply existing=3 added=0 missing=0"]);
            assert!(stderr.is_empty());
            assert!(!exe.get() && !guard.get(), "ready repeats may not retain stale leases");
        }
        assert_eq!(calls.get(), 3, "each explicit valid invocation observes fresh backend result");
    }

    #[test]
    fn w53_unconfirmed_lepton_retry_never_calls_backend() {
        let (code, stdout, stderr) = run_check(&[CMD, "--apply"], |_| {
            panic!("an unconfirmed apply must not reach the maintenance backend")
        });
        assert_eq!(code, Some(2));
        assert!(stdout.is_empty());
        assert_eq!(stderr, [USAGE]);
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod process {
    fn relevant_name(bytes: &[u8]) -> bool {
        let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
        let bare = bytes
            .rsplit(|b| *b == b'/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let name = bare.as_slice();
        [
            b"aurora".as_slice(),
            b"lepton",
            b"liblepton",
            b"podman",
            b"conmon",
            b"crun",
            b"runc",
            b"containerd-shim",
            b"rootlessport",
            // Rootless Podman uses pasta; its surviving network helper also
            // prevents a maintenance-idle claim after the launcher exits.
            b"pasta",
            b"passt",
        ]
        .iter()
        .any(|p| {
            name.strip_prefix(*p).is_some_and(|rest| {
                rest.is_empty() || matches!(rest.first(), Some(b'-' | b'.' | b'_'))
            })
        })
    }

    pub(super) fn game_scope(value: &[u8]) -> bool {
        value.split(|&b| matches!(b, b'/' | b'=' | b':')).any(|s| {
            let s = s.strip_suffix(b".scope").unwrap_or(s);
            s.starts_with(b"app-aurora-game")
                || s.starts_with(b"libpod-")
                || s.starts_with(b"docker-")
                || s.starts_with(b"cri-containerd-")
        })
    }

    pub(super) fn active_command(exe: &[u8], cmd: &[u8], cgroup: &[u8]) -> bool {
        relevant_name(exe)
            || cgroup.split(|&b| b == b'\n').any(game_scope)
            || cmd.split(|&b| b == 0).enumerate().any(|(i, arg)| {
                (i == 0 && relevant_name(arg))
                    || game_scope(arg)
                    || arg.split(|&b| matches!(b, b'/' | b'=')).any(|part| {
                        part.eq_ignore_ascii_case(b"lepton")
                            || part.eq_ignore_ascii_case(b"lepton-armada")
                            || part.eq_ignore_ascii_case(b"liblepton")
                            || part.eq_ignore_ascii_case(b"liblepton.sh")
                    })
            })
    }

    // Only for denied /proc/PID/exe access. This host uses cgroup v2.
    // Do not mistake missing or ambiguous proc data for an idle system.
    pub(super) fn host_service(
        uid: u32,
        ids: [u32; 4],
        comm: &[u8],
        args: &[u8],
        cgroup: &[u8],
        login_ancestor: bool,
    ) -> bool {
        let Some(name) = comm.strip_suffix(b"\n") else {
            return false;
        };
        let Some(cg) = cgroup
            .strip_prefix(b"0::/")
            .and_then(|s| s.strip_suffix(b"\n"))
        else {
            return false;
        };
        if name.is_empty()
            || name.contains(&b'\n')
            || cg.contains(&b'\n')
            || !args.ends_with(&[0])
            || active_command(name, args, cgroup)
        {
            return false;
        }
        let first = args.split(|&b| b == 0).next().unwrap_or_default();
        let base = first.rsplit(|&b| b == b'/').next().unwrap_or_default();
        let same = ids == [uid; 4];
        // Protected system services can legitimately rewrite their title.
        // The unit must be a service directly below system.slice (or its
        // child slices), never a session/scope or a delegated subtree.
        let service = |path: &[u8]| {
            let mut parts = path.rsplit(|&b| b == b'/');
            let leaf = parts.next().unwrap_or_default();
            leaf.len() > 8
                && leaf.ends_with(b".service")
                && !relevant_name(leaf)
                && parts.all(|s| s.len() > 6 && s.ends_with(b".slice") && !relevant_name(s))
        };
        if first.is_empty()
            || args
                .split(|&b| b == 0 || b.is_ascii_whitespace())
                .any(|arg| {
                    arg.split(|&b| matches!(b, b'/' | b'=' | b':'))
                        .any(relevant_name)
                })
        {
            return false;
        }
        if let Some(path) = cg.strip_prefix(b"system.slice/") {
            return same && service(path);
        }
        let prefix = format!("user.slice/user-{uid}.slice/");
        let manager = format!("user@{uid}.service/init.scope");
        if let Some(role) = cg.strip_prefix(prefix.as_bytes()) {
            if role == manager.as_bytes() && same {
                return (name == b"systemd" && base == name)
                    || (name == b"(sd-pam)" && first == name);
            }
            if let Some(path) = role.strip_prefix(format!("user@{uid}.service/").as_bytes()) {
                return service(path)
                    && name == b"fusermount3"
                    && base == name
                    && ids[0] == uid
                    && ids[1] == 0
                    && ids.iter().all(|&n| n == uid || n == 0);
            }
            if login_ancestor
                && role.starts_with(b"session-")
                && role.ends_with(b".scope")
                && !role.contains(&b'/')
                && same
            {
                return (name == b"sshd" && first.starts_with(b"sshd: "))
                    || (name == b"sshd-session" && first.starts_with(b"sshd-session: "));
            }
        }
        false
    }

    #[cfg(test)]
    mod tests {
        const IDS: [u32; 4] = [1000; 4];
        const INIT: &[u8] = b"0::/user.slice/user-1000.slice/user@1000.service/init.scope\n";
        const USER: &[u8] =
            b"0::/user.slice/user-1000.slice/user@1000.service/app.slice/helper.service\n";
        const SSH: &[u8] = b"0::/user.slice/user-1000.slice/session-7.scope\n";
        const SYSTEM: &[u8] = b"0::/system.slice/example.slice/host.service\n";

        fn host_service(uid: u32, ids: [u32; 4], comm: &[u8], args: &[u8], cgroup: &[u8]) -> bool {
            super::host_service(uid, ids, comm, args, cgroup, false)
        }

        #[test]
        fn session_role_requires_the_maintenance_login_ancestor() {
            let login = |ancestor, cg: &[u8]| {
                super::host_service(
                    1000,
                    IDS,
                    b"sshd-session\n",
                    b"sshd-session: user@notty\0",
                    cg,
                    ancestor,
                )
            };
            assert!(login(true, SSH));
            assert!(!login(false, SSH));
            assert!(!login(true, USER));
            assert!(!login(
                true,
                b"0::/user.slice/user-1001.slice/session-7.scope\n"
            ));
            assert!(!super::host_service(
                1000,
                IDS,
                b"sshd-session\n",
                b"sshd-session: user\0podman\0",
                SSH,
                true
            ));
        }

        #[test]
        fn protected_host_roles_have_independent_evidence() {
            assert!(host_service(
                1000,
                IDS,
                b"helper\n",
                b"rewritten title\0",
                SYSTEM
            ));
            assert!(host_service(
                1000,
                IDS,
                b"systemd\n",
                b"/usr/lib/systemd/systemd\0--user\0",
                INIT
            ));
            assert!(host_service(1000, IDS, b"(sd-pam)\n", b"(sd-pam)\0", INIT));
            assert!(host_service(
                1000,
                [1000, 0, 0, 0],
                b"fusermount3\n",
                b"fusermount3\0",
                USER
            ));
        }

        #[test]
        fn related_workload_wins_over_host_role() {
            for argv in [
                b"aurora.wave127\0".as_slice(),
                b"sh\0/usr/bin/lepton\0",
                b"podman\0run\0",
                b"host\0--scope=app-aurora-game123.scope\0",
                b"helper: /usr/bin/crun\0",
                b"host\0--rootfs=/guest/Lepton/images/rootfs\0",
            ] {
                assert!(!host_service(1000, IDS, b"helper\n", argv, SYSTEM));
            }
            assert!(!host_service(1000, IDS, b"conmon\n", b"helper\0", SYSTEM));
            assert!(!host_service(
                1000,
                IDS,
                b"helper\n",
                b"helper\0",
                b"0::/system.slice/libpod-1.service\n"
            ));
            assert!(!host_service(
                1000,
                IDS,
                b"helper\n",
                b"helper\0",
                b"0::/system.slice/aurora.service\n"
            ));
        }

        #[test]
        fn w53_m28w_rootless_network_helper_is_not_an_idle_runtime() {
            // These are synthetic process records, not live /proc or commands.
            for name in [b"pasta".as_slice(), b"pasta.avx2", b"passt", b"passt-helper"] {
                assert!(super::active_command(name, b"", b""));
                let mut args = name.to_vec();
                args.push(0);
                assert!(super::active_command(b"helper", &args, b""));
                assert!(!host_service(1000, IDS, b"helper\n", &args, SYSTEM));
            }
            assert!(!super::active_command(b"pastafile", b"helper\0", b""));
            assert!(!super::active_command(b"helper", b"helper\0unrelated pasta notes\0", b""));
        }

        #[test]
        fn ambiguous_or_unbound_role_fails_closed() {
            for cg in [
                USER,
                SSH,
                INIT,
                b"",
                b"0::/system.slice/a.service/child.service\n",
                b"0::/system.slice/s.session\n",
                b"0::/system.slice/a.service\n0::/x\n",
            ] {
                assert!(!host_service(1000, IDS, b"helper\n", b"helper\0", cg));
            }
            assert!(!host_service(1000, IDS, b"systemd\n", b"other\0", INIT));
            assert!(!host_service(1000, IDS, b"sshd-session\n", b"other\0", SSH));
            assert!(!host_service(
                1000,
                IDS,
                b"fusermount3\n",
                b"fusermount3\0",
                USER
            ));
            assert!(!host_service(
                1000,
                [1000, 0, 42, 0],
                b"fusermount3\n",
                b"fusermount3\0",
                USER
            ));
            assert!(!host_service(
                1000,
                [1000, 0, 0, 0],
                b"helper\n",
                b"helper\0",
                SYSTEM
            ));
            assert!(!host_service(1000, IDS, b"helper\n", b"", SYSTEM));
            assert!(!host_service(1000, IDS, b"helper\n", b"helper", SYSTEM));
        }
    }
}
