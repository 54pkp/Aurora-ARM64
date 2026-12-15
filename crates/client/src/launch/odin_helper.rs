//! The short-lived Proton prefix initializer. Never use this for a game,
//! a persistent server, a shared prefix, or a process found by name.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Stage {
    Running,
    Completed,
}

/// Only a completed setup can be skipped by a subsequent launch. While a
/// worker is active, Play must not fall through to starting the game.
#[derive(Default)]
pub(crate) struct PrefixSetups(Arc<Mutex<HashMap<u32, Stage>>>);

impl PrefixSetups {
    pub(crate) fn running(&self, id: u32) -> bool {
        self.0.lock().unwrap().get(&id) == Some(&Stage::Running)
    }

    pub(crate) fn attempted(&self, id: u32) -> bool {
        self.0.lock().unwrap().contains_key(&id)
    }

    pub(crate) fn begin(&self, id: u32) -> Option<Setup> {
        use std::collections::hash_map::Entry;
        if id == 0 {
            return None;
        }
        let mut jobs = self.0.lock().unwrap();
        let Entry::Vacant(entry) = jobs.entry(id) else { return None };
        entry.insert(Stage::Running);
        Some(Setup {
            id,
            jobs: Arc::clone(&self.0),
        })
    }
}

pub(crate) struct Setup {
    id: u32,
    jobs: Arc<Mutex<HashMap<u32, Stage>>>,
}

impl Setup {
    pub(crate) fn completed(self) {
        self.jobs.lock().unwrap().insert(self.id, Stage::Completed);
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        // A failed or cancelled worker leaves no sticky "already initialized"
        // state. A subsequent explicit Play can retry.
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.get(&self.id) == Some(&Stage::Running) {
            jobs.remove(&self.id);
        }
    }
}

#[derive(Debug)]
pub(crate) enum Failure {
    Start(std::io::Error),
    Command(String),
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
            Self::Start(_) | Self::Command(_) => "Proton setup failed. Check the compatibility tool and try again.",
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
            Self::Timeout(seconds) => write!(f, "prefix setup timed out after {seconds}s"),
            Self::Cleanup(e) => write!(f, "prefix helper cleanup incomplete: {e}"),
        }
    }
}

#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
mod isolated {
    use super::Failure;
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// Keep the child unreaped until the last signal. A zombie still reserves
    /// its PID, so the kernel cannot recycle the group leader's ID underneath
    /// us. Never cache or accept a PID from the caller.
    fn signal_private_group(child: &Child, signal: libc::c_int) -> io::Result<()> {
        let pid = libc::pid_t::try_from(child.id()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: these syscalls only take integers. A session created with
        // setsid starts with this process alone. Unrelated games and existing
        // wineservers cannot join it. Check ownership before both signals.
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
        }
        Ok(())
    }

    fn expire(child: &mut Child) -> Result<(), Failure> {
        // No wait/try_wait between TERM and KILL, even if the leader exits
        // immediately and its workers ignore the first signal.
        let cleanup = signal_private_group(child, libc::SIGTERM).and_then(|_| {
            std::thread::sleep(Duration::from_millis(500));
            signal_private_group(child, libc::SIGKILL)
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
            match child.try_wait().map_err(|e| Failure::Cleanup(e.to_string()))? {
                Some(s) if s.success() => return Ok(()),
                Some(s) => return Err(Failure::Command(format!("exited with {s}"))),
                None if start.elapsed() >= limit => {
                    expire(&mut child)?;
                    return Err(Failure::Timeout(limit.as_secs()));
                }
                None => std::thread::sleep(Duration::from_millis(200).min(limit.saturating_sub(start.elapsed()))),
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
        assert!(!jobs.attempted(7));
        assert!(jobs.running(9));
        let retry = jobs.begin(7).unwrap();
        retry.completed();
        assert!(!jobs.running(7));
        assert!(jobs.attempted(7));
        assert!(jobs.begin(7).is_none());
        drop(other);
        assert!(!jobs.attempted(9));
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
        assert!(matches!(result, Err(Failure::Timeout(1))));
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
}
