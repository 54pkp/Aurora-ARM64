//! The short-lived Proton prefix initializer. Never use this for a game,
//! a persistent server, a shared prefix, or a process found by name.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}};

/// An active initializer serializes the actor's setup work. A retained
/// unverified initializer is a distinct instance, not an AppID-wide lock.
#[derive(Default)]
pub(crate) struct PrefixSetups(Arc<Mutex<HashMap<u32, u64>>>);

impl PrefixSetups {
    pub(crate) fn running(&self, id: u32) -> bool {
        self.0.lock().unwrap().contains_key(&id)
    }

    pub(crate) fn begin(&self, id: u32) -> Option<Setup> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if id == 0 { return None; }
        let mut jobs = self.0.lock().unwrap();
        if jobs.contains_key(&id) { return None; }
        let instance = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
            |value| value.checked_add(1)).ok()?;
        jobs.insert(id, instance);
        Some(Setup { id, instance, jobs: Arc::clone(&self.0) })
    }
}

pub(crate) struct Setup {
    id: u32,
    instance: u64,
    jobs: Arc<Mutex<HashMap<u32, u64>>>,
}

impl Setup {
    pub(crate) fn instance(&self) -> u64 { self.instance }

    /// The session has transferred this exact initializer to its physical
    /// copy quarantine. Retire only the actor's active scheduling entry;
    /// keep this value with the physical lease, never release a newer setup.
    pub(crate) fn detach_active(&self) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.get(&self.id) == Some(&self.instance) { jobs.remove(&self.id); }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.detach_active();
    }
}

#[cfg(test)]
#[test]
fn w29_retained_setup_instance_does_not_release_replacement() {
    let jobs = PrefixSetups::default();
    let retained = jobs.begin(42).unwrap();
    let first = retained.instance();
    retained.detach_active();
    let other = jobs.begin(42).unwrap();
    assert_ne!(first, other.instance());
    assert!(jobs.running(42));
    drop(retained);
    assert!(jobs.running(42));
    drop(other);
    assert!(!jobs.running(42));
}

#[derive(Debug)]
pub(crate) enum Failure {
    Start(std::io::Error),
    Command(String),
    Exited(std::process::ExitStatus),
    Timeout(u64),
    Cleanup(String),
}

impl Failure {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Start(e) if e.kind() == std::io::ErrorKind::NotFound => {
                "Proton setup could not start. Check that the launcher, its interpreter and the game folder are still available."
            }
            Self::Start(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                "The system denied access to Proton setup. Check execute permissions and library drive mount options."
            }
            Self::Exited(status) if status.code() == Some(255) =>
                "Proton setup exited with code 255. Check the selected compatibility tool and reconnect its library drive before retrying.",
            Self::Exited(status) if status.code().is_none() =>
                "Proton setup was interrupted. Check the library drive and retry from the game.",
            Self::Start(_) | Self::Command(_) | Self::Exited(_) => "Proton setup failed. Check the compatibility tool and try again.",
            Self::Timeout(_) => "Proton setup timed out. Launch stopped. Press Play to retry.",
            Self::Cleanup(_) => "Proton setup stopped. Check for remaining setup processes before retrying.",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start(e) => write!(f, "prefix helper start: {e}"),
            Self::Command(e) => f.write_str(e),
            Self::Exited(status) => write!(f, "prefix helper exited with {status}"),
            Self::Timeout(seconds) => write!(f, "prefix setup timed out after {seconds}s"),
            Self::Cleanup(e) => write!(f, "prefix helper cleanup incomplete: {e}"),
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_proc_stat_ids(stat: &str) -> Option<(bool, u32, u32)> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    let sid = fields.next()?.parse::<u32>().ok()?;
    let live = !matches!(state, "Z" | "X" | "x");
    Some((live, pgrp, sid))
}

/// A /proc entry can disappear or be recycled between getsid and reading
/// stat. A failed observation is not proof of a remaining private worker;
/// recheck the kernel identity, and reject any still-ours/unknown member.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn session_member_live(
    leader: u32,
    mut session_id: impl FnMut() -> std::io::Result<Option<u32>>,
    stat: impl FnOnce() -> std::io::Result<String>,
) -> std::io::Result<bool> {
    use std::io;
    let before = session_id();
    if matches!(&before, Ok(None)) || matches!(&before, Ok(Some(sid)) if *sid != leader) {
        return Ok(false);
    }
    let observation = stat().and_then(|s| {
        parse_proc_stat_ids(&s).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid private session stat"))
    });
    match observation {
        // A valid stat from a distinct session proves this observation is
        // unrelated even if getsid failed. Never skip unreadable own tasks.
        Ok((_, _, sid)) if sid != leader => Ok(false),
        Ok((live, _, _)) => before.map(|_| live),
        Err(error) => match session_id() {
            // Do not mistake an exit/recycled PID for failed cleanup.
            Ok(None) => Ok(false),
            Ok(Some(sid)) if sid != leader => Ok(false),
            // An error/empty stat of a still-owned or unidentifiable task
            // is not clearance. Preserve the failure, never report Timeout
            // as though cleanup succeeded.
            Ok(Some(_)) => Err(error),
            Err(identity) => Err(io::Error::new(error.kind(), format!("{error}; session recheck: {identity}"))),
        },
    }
}

#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
mod isolated {
    use super::{Failure, session_member_live};
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// Live (non-zombie) processes other than `leader` belonging to the
    /// helper's private `setsid` session (`sid == leader`).
    fn session_other_live(leader: u32) -> io::Result<Vec<u32>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if pid == leader || pid <= 1 {
                continue;
            }
            // Use the kernel's session identity to dismiss unrelated tasks.
            // A just-exited worker may vanish during the stat read; only a
            // verified departure permits skipping that failed observation.
            let native_pid = libc::pid_t::try_from(pid).map_err(|_| io::ErrorKind::InvalidData)?;
            let session_id = || {
                let sid = unsafe { libc::getsid(native_pid) };
                if sid >= 0 { return Ok(Some(sid as u32)); }
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) { Ok(None) } else { Err(error) }
            };
            if session_member_live(leader, session_id, || std::fs::read_to_string(entry.path().join("stat")))? {
                out.push(pid);
            }
        }
        Ok(out)
    }

    // Never signal a numeric secondary PID. Pin it, re-check that it belongs
    // to this private session, then signal exactly that handle or fail closed.
    fn signal_secondary(member: u32, leader: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let pid = libc::pid_t::try_from(member).map_err(|_| io::ErrorKind::InvalidInput)?;
        if pid <= 1 || member == std::process::id() {
            return Ok(());
        }
        // The kernel already signalled the primary group while the private
        // leader was unreaped. Those members do not require pidfd support.
        if unsafe { libc::getsid(pid) } != leader || unsafe { libc::getpgid(pid) } == leader {
            return Ok(());
        }
        let rc = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::ESRCH) { Ok(()) } else { Err(e) };
        }
        // SAFETY: pidfd_open returned a new, exclusively owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(rc as i32) };
        if unsafe { libc::getsid(pid) } != leader || unsafe { libc::getpgid(pid) } == leader {
            return Ok(());
        }
        let rc = unsafe {
            libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0u32)
        };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) { return Err(e); }
        }
        Ok(())
    }

    /// Observe whether `pid` has exited without reaping it (`WNOWAIT`), so the
    /// zombie keeps its PID reserved while we drain and stop any residual
    /// `wineserver` / `wineboot` / FEX workers in its private session.
    fn child_exited_nowait(pid: u32) -> io::Result<bool> {
        if pid == 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid writable memory; `WNOWAIT | WNOHANG` checks
        // child exit status without blocking or reaping.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return Ok(info.si_signo != 0);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        Err(err)
    }

    /// Keep the child unreaped until the last signal. A zombie still reserves
    /// its PID, so the kernel cannot recycle the group leader's ID underneath
    /// us. Never cache or accept a PID from the caller.
    fn signal_private_session(child: &Child, signal: libc::c_int) -> io::Result<()> {
        let pid = libc::pid_t::try_from(child.id()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: these syscalls only take integers. A session created with
        // setsid starts with this process alone. Unrelated games and existing
        // wineservers cannot join it. Check ownership before every signal.
        unsafe {
            if pid <= 1 || libc::getpgrp() == pid || libc::getsid(pid) != pid || libc::getpgid(pid) != pid {
                return Err(io::Error::other("the prefix helper does not own a private session"));
            }
            if libc::kill(-pid, signal) != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            for member in session_other_live(child.id())? {
                signal_secondary(member, pid, signal)?;
            }
        }
        Ok(())
    }

    /// Wait briefly for healthy `wineserver`/FEX workers in this private
    /// session to flush and exit after the leader exits, then terminate any
    /// remaining session members (TERM -> KILL) before the leader is reaped.
    fn drain_and_cleanup_private_session(child: &Child, flush_grace: Duration) -> io::Result<()> {
        let leader = child.id();
        if session_other_live(leader)?.is_empty() {
            return Ok(());
        }
        let flush_deadline = Instant::now() + flush_grace;
        while !session_other_live(leader)?.is_empty() && Instant::now() < flush_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if session_other_live(leader)?.is_empty() {
            return Ok(());
        }
        signal_private_session(child, libc::SIGTERM)?;
        let term_deadline = Instant::now() + Duration::from_millis(500);
        while !session_other_live(leader)?.is_empty() && Instant::now() < term_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if !session_other_live(leader)?.is_empty() {
            signal_private_session(child, libc::SIGKILL)?;
            wait_for_private_session_exit(leader)?;
        }
        Ok(())
    }

    fn wait_for_private_session_exit(leader: u32) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(200);
        while !session_other_live(leader)?.is_empty() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "private prefix workers did not exit"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn expire(child: &mut Child) -> Result<(), Failure> {
        // No wait/try_wait between TERM and KILL, even if the leader exits
        // immediately and its workers ignore the first signal.
        let stage = |name: &str, error: io::Error| io::Error::new(error.kind(), format!("{name}: {error}"));
        let cleanup = signal_private_session(child, libc::SIGTERM).map_err(|e| stage("TERM", e)).and_then(|_| {
            std::thread::sleep(Duration::from_millis(500));
            signal_private_session(child, libc::SIGKILL).map_err(|e| stage("KILL", e))?;
            wait_for_private_session_exit(child.id()).map_err(|e| stage("exit verification", e))
        });
        if cleanup.is_err() {
            // No broad fallback on failure. Only the direct child is ours
            // beyond doubt. Surface the incomplete cleanup to the caller.
            let _ = child.kill();
        }
        child.wait().map_err(|e| Failure::Cleanup(e.to_string()))?;
        cleanup.map_err(|e| Failure::Cleanup(e.to_string()))
    }

    pub(super) fn run(cmd: &mut Command, limit: Duration) -> Result<(), Failure> {
        // SAFETY: only async-signal-safe setsid(2) and an errno read between
        // fork and exec. Refuse to spawn if isolation cannot be established.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(Failure::Start)?;
        let start = Instant::now();
        loop {
            match child_exited_nowait(child.id()) {
                Ok(true) => {
                    let observed_elapsed = start.elapsed();
                    let flush_grace = Duration::from_millis(500).min(limit.saturating_sub(observed_elapsed));
                    let cleanup = drain_and_cleanup_private_session(&child, flush_grace);
                    let status = child.wait().map_err(|e| Failure::Cleanup(e.to_string()))?;
                    cleanup.map_err(|e| Failure::Cleanup(e.to_string()))?;
                    if observed_elapsed > limit {
                        return Err(Failure::Timeout(limit.as_secs()));
                    }
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(Failure::Exited(status))
                    };
                }
                Ok(false) => {
                    if start.elapsed() >= limit {
                        expire(&mut child)?;
                        return Err(Failure::Timeout(limit.as_secs()));
                    }
                    std::thread::sleep(Duration::from_millis(200).min(limit.saturating_sub(start.elapsed())));
                }
                Err(e) => match child.try_wait().map_err(|e| Failure::Cleanup(e.to_string()))? {
                    // try_wait reaped the child. Its PID no longer establishes
                    // ownership; do not signal or report verified cleanup.
                    Some(_) => return Err(Failure::Cleanup(e.to_string())),
                    None if start.elapsed() >= limit => {
                        expire(&mut child)?;
                        return Err(Failure::Timeout(limit.as_secs()));
                    }
                    None => std::thread::sleep(Duration::from_millis(200).min(limit.saturating_sub(start.elapsed()))),
                },
            }
        }
    }
}

#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
pub(crate) fn run(cmd: &mut std::process::Command, limit: std::time::Duration) -> Result<(), Failure> {
    isolated::run(cmd, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_start_errors_do_not_report_a_failed_run_or_leak_paths() {
        use std::io::{Error, ErrorKind};
        let message = |kind| Failure::Start(Error::new(kind, "private-path")).message();
        let failed = Failure::Command("exited with status 1".into()).message();
        let missing = message(ErrorKind::NotFound);
        let denied = message(ErrorKind::PermissionDenied);
        assert_ne!(missing, denied);
        for reason in [missing, denied] {
            assert_ne!(reason, failed);
            assert!(!reason.contains("private-path"));
        }
        assert_eq!(message(ErrorKind::Other), failed);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn setup_255_reports_code_and_recovery_not_a_guessed_cause() {
        #[cfg(unix)]
        let status = <std::process::ExitStatus as std::os::unix::process::ExitStatusExt>::from_raw(255 << 8);
        #[cfg(windows)]
        let status = <std::process::ExitStatus as std::os::windows::process::ExitStatusExt>::from_raw(255);
        let error = Failure::Exited(status);
        assert!(error.message().contains("code 255"));
        assert!(error.message().contains("library drive"));
        assert!(!error.message().contains("Steam handoff"));
    }

    #[test]
    fn launch_host_policy_setup_cannot_be_skipped_by_a_second_play() {
        let jobs = PrefixSetups::default();
        assert!(jobs.begin(0).is_none());
        let running = jobs.begin(7).unwrap();
        assert!(jobs.running(7));
        assert!(jobs.begin(7).is_none());
        let other = jobs.begin(9).unwrap();
        drop(running);
        assert!(!jobs.running(7));
        assert!(jobs.running(9));
        let retry = jobs.begin(7).unwrap();
        drop(retry);
        assert!(!jobs.running(7));
        // Even an earlier successful run cannot bless this new turn by AppId.
        assert!(jobs.begin(7).is_some());
        drop(other);
        assert!(!jobs.running(9));
    }

    #[test]
    fn launch_host_policy_setup_dropped_worker_releases_lease() {
        let jobs = PrefixSetups::default();
        let worker = jobs.begin(17).unwrap();
        std::thread::spawn(move || drop(worker)).join().unwrap();
        assert!(jobs.begin(17).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launch_host_policy_setup_reaps_normal_and_failed_commands() {
        use std::process::Command;
        use std::time::Duration;
        let limit = Duration::from_secs(5);
        run(Command::new("/bin/sh").args(["-c", "exit 0"]), limit).unwrap();
        assert!(
            run(Command::new("/bin/sh").args(["-c", "exit 19"]), limit)
                .unwrap_err()
                .to_string()
                .contains("19")
        );
        let error = run(Command::new("/bin/sh").args(["-c", "exit 255"]), limit).unwrap_err();
        assert!(matches!(&error, Failure::Exited(status) if status.code() == Some(255)));
        assert!(error.message().contains("code 255"));
        assert!(run(&mut Command::new("/nonexistent/aurora-test-helper"), limit).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launch_host_policy_setup_timeout_stops_own_worker_only() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let temp = tempfile::tempdir().unwrap();
        // Neither process is Wine. A matching command in the same temporary
        // directory stands in for an unrelated session using a shared path.
        let mut unrelated = Command::new("/bin/sleep")
            .arg("8")
            .current_dir(temp.path())
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut helper = Command::new("/bin/sh");
        helper.current_dir(temp.path()).args([
            "-c",
            r#"
            echo "$$" > leader
            trap 'echo yes > term; exit 0' TERM
            (trap '' TERM; exec /bin/sleep 8) &
            echo "$!" > worker
            wait
        "#,
        ]);
        let result = run(&mut helper, Duration::from_secs(1));
        let preserved = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        unrelated.wait().unwrap();
        assert!(preserved);
        assert!(matches!(&result, Err(Failure::Timeout(1))), "expected verified timeout; got {result:?}");
        assert!(temp.path().join("term").is_file());
        let pid = |name: &str| -> u32 {
            std::fs::read_to_string(temp.path().join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        // The immediate child is reaped. A grandchild may briefly be a
        // zombie until the surrounding init reaps it.
        let leader = pid("leader");
        let worker = pid("worker");
        assert_ne!(worker, leader);
        let live = |pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| s.rsplit_once(") ").and_then(|(_, fields)| fields.as_bytes().first().copied()))
                .is_some_and(|state| !matches!(state, b'Z' | b'X'))
        };
        let until = Instant::now() + Duration::from_secs(2);
        while live(worker) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!std::path::Path::new(&format!("/proc/{leader}")).exists());
        assert!(!live(worker));
    }

    #[test]
    fn m9_private_session_observation_distinguishes_departures_from_unverified_workers() {
        use std::io::{Error, ErrorKind};
        let check = |after| {
            let mut first = true;
            let mut after = Some(after);
            session_member_live(7, || {
                if std::mem::replace(&mut first, false) { Ok(Some(7)) } else { after.take().unwrap() }
            }, || Ok(String::new()))
        };
        // A partial or empty stat after the group signal is not an error
        // when the kernel confirms the task has exited or changed identity.
        assert!(!check(Ok(None)).unwrap());
        assert!(!check(Ok(Some(99))).unwrap());
        assert_eq!(check(Ok(Some(7))).unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(check(Err(Error::from(ErrorKind::PermissionDenied))).is_err());

        let mut first = true;
        assert!(!session_member_live(7, || {
            if std::mem::replace(&mut first, false) { Ok(Some(7)) } else { Ok(None) }
        }, || Err(Error::from(ErrorKind::NotFound))).unwrap());
        assert!(session_member_live(7, || Ok(Some(7)), || Err(Error::from(ErrorKind::NotFound))).is_err());

        // An inaccessible unrelated task cannot poison a private scan; its
        // valid stat must show a different session, not just an error.
        assert!(!session_member_live(7, || Err(Error::from(ErrorKind::PermissionDenied)),
            || Ok("10 (other) R 1 99 99".into())).unwrap());
        assert!(session_member_live(7, || Err(Error::from(ErrorKind::PermissionDenied)),
            || Ok("10 (own) R 1 7 7".into())).is_err());
        assert!(session_member_live(7, || Ok(Some(7)), || Ok("10 (own) R 1 7 7".into())).unwrap());
        assert!(!session_member_live(7, || Ok(Some(7)), || Ok("10 (own) Z 1 7 7".into())).unwrap());
        assert!(!session_member_live(7, || Ok(Some(99)), || panic!("unrelated session must not be read")).unwrap());
    }

    #[test]
    fn parse_proc_stat_ids_handles_spaces_and_parentheses_in_comm() {
        assert_eq!(
            parse_proc_stat_ids("1234 (wineserver) S 1 1000 1000 0 -1"),
            Some((true, 1000, 1000))
        );
        assert_eq!(
            parse_proc_stat_ids("4321 (wineboot (1).exe) R 1234 2000 1000 0 -1"),
            Some((true, 2000, 1000))
        );
        assert_eq!(
            parse_proc_stat_ids("4322 (FEXServer) Z 1234 1000 1000 0 -1"),
            Some((false, 1000, 1000))
        );
        assert_eq!(parse_proc_stat_ids("malformed"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launch_host_policy_setup_reaps_residual_workers_on_normal_exit() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let temp = tempfile::tempdir().unwrap();
        let mut unrelated = Command::new("/bin/sleep")
            .arg("8")
            .current_dir(temp.path())
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut helper = Command::new("/bin/sh");
        helper.current_dir(temp.path()).args([
            "-c",
            r#"
            echo "$$" > leader
            (trap '' TERM; exec /bin/sleep 8) &
            echo "$!" > worker
            exit 0
        "#,
        ]);
        run(&mut helper, Duration::from_secs(5)).unwrap();
        let preserved = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        unrelated.wait().unwrap();
        assert!(preserved, "unrelated sibling process must stay untouched");

        let pid = |name: &str| -> u32 {
            std::fs::read_to_string(temp.path().join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let leader = pid("leader");
        let worker = pid("worker");
        assert_ne!(worker, leader);
        let live = |pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| parse_proc_stat_ids(&s))
                .is_some_and(|(is_live, _, _)| is_live)
        };
        let until = Instant::now() + Duration::from_secs(2);
        while live(worker) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!std::path::Path::new(&format!("/proc/{leader}")).exists());
        assert!(!live(worker), "residual session worker must not outlive prefix setup");
    }
}
