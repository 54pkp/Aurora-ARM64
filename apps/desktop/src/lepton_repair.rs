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
    let apply = match mode(args)? {
        Ok(apply) => apply,
        Err(err) => {
            eprintln!("{err}");
            return Some(2);
        }
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let result = arm::run(apply);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let result: Result<(usize, usize, usize), String> = Err("requires Linux ARM64".into());
    Some(match result {
        Ok((existing, added, missing)) => {
            println!(
                "lepton app=3029110 mode={} existing={existing} added={added} missing={missing}",
                if apply { "apply" } else { "check" }
            );
            if missing == 0 { 0 } else { 3 }
        }
        Err(err) => {
            eprintln!("Lepton maintenance refused or failed: {err}");
            1
        }
    })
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
        result.ok_or_else(|| invalid("no installed Lepton 3029110 library"))
    }

    // Per-UID process-lifetime guard. Unlike a lockfile, check mode creates
    // nothing on disk. The client's library lock is authoritative for writers/ACF.
    fn maintenance_guard(uid: u32) -> io::Result<UnixListener> {
        let address = SocketAddr::from_abstract_name(format!("aurora-lepton-rootfs-v1-{uid}"))?;
        UnixListener::bind_addr(&address)
            .map_err(|_| invalid("concurrent maintenance or unavailable guard"))
    }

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
        ]
        .iter()
        .any(|p| {
            name.strip_prefix(*p).is_some_and(|rest| {
                rest.is_empty() || matches!(rest.first(), Some(b'-' | b'.' | b'_'))
            })
        })
    }

    fn game_scope(value: &[u8]) -> bool {
        value.split(|&b| matches!(b, b'/' | b'=' | b':')).any(|s| {
            let s = s.strip_suffix(b".scope").unwrap_or(s);
            s.starts_with(b"app-aurora-game")
                || s.starts_with(b"libpod-")
                || s.starts_with(b"docker-")
                || s.starts_with(b"cri-containerd-")
        })
    }

    fn active_command(exe: &[u8], cmd: &[u8], cgroup: &[u8]) -> bool {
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

    fn inspect_process(path: &Path, uid: u32, self_exe: &fs::Metadata) -> io::Result<()> {
        let status = fs::read_to_string(path.join("status"))?;
        let real: u32 = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| invalid("could not identify process owner"))?;
        if real != uid {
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
        let info = fs::metadata(&binary)?;
        if info.ino() == self_exe.ino() && info.dev() == self_exe.dev() {
            return Err(invalid("another Aurora instance is active"));
        }
        let exe = fs::read_link(&binary)?;
        let cgroup = fs::read(path.join("cgroup"))?;
        let mut args = Vec::new();
        const MAX: u64 = 1 << 20;
        File::open(path.join("cmdline"))?
            .take(MAX + 1)
            .read_to_end(&mut args)?;
        if args.is_empty() || args.len() as u64 > MAX {
            return Err(invalid("cannot exclude active Lepton workload"));
        }
        if active_command(exe.as_os_str().as_bytes(), &args, &cgroup) {
            return Err(invalid(
                "Aurora, a game, or a container is active; close it first",
            ));
        }
        Ok(())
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
        let guard = maintenance_guard(uid)?;
        let root = home.join(".local/share/Steam");
        let lib = installed_library(&root, uid)?;
        if apply && installed_library(&root, uid)? != lib {
            return Err(invalid("library selection changed"));
        }
        require_idle(uid)?;
        Ok((root, lib, guard))
    }

    pub(super) fn run(apply: bool) -> Result<(usize, usize, usize), String> {
        let _executable = super::executable_lease(true)
            .map_err(|e| format!("executable lease unavailable: {e}"))?;
        let (root, lib, _guard) = preflight(apply).map_err(|e| e.to_string())?;
        // The backend revalidates app 3029110, installed depot 3029111/GID
        // 5651209366699977846 and trusted manifest under the shared library lock.
        client::download::repair_lepton_rootfs(&root, &lib, apply)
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
}
