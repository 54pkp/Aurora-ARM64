//! User-requested shutdown of the Lepton launcher we started. Losing the
//! Wayland window does not mean Android's lepton.app_exited became true.

use super::{ResolvedShortcutLaunch, RunningShortcut};
use std::path::{Path, PathBuf};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::time::{Duration, Instant};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const STOP_CONFIRMATION_WAIT: Duration = Duration::from_secs(10);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Ready,
    Requested(Instant),
    Failed,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Stop {
    // This bounds only UI presentation. Expiry neither confirms exit nor
    // authorizes a second signal. The existing waiter owns exit evidence.
    fn confirmation_wait(self, now: Instant) -> Option<Duration> {
        let Self::Requested(at) = self else { return None };
        Some(STOP_CONFIRMATION_WAIT.saturating_sub(now.saturating_duration_since(at)))
    }

    fn send_once(&mut self, now: Instant, send: impl FnOnce() -> bool) -> bool {
        if *self != Self::Ready {
            return false;
        }
        let sent = send();
        *self = if sent { Self::Requested(now) } else { Self::Failed };
        sent
    }
}

struct Binding {
    owner: u64,
    launch: RunningShortcut,
    app: u32,
    shortcut: ResolvedShortcutLaunch,
    launcher: PathBuf,
    apk: PathBuf,
}

impl Binding {
    fn new(owner: u64, launch: RunningShortcut, row: &ResolvedShortcutLaunch, data: &Path) -> Option<Self> {
        let app = launch.app_id.filter(|id| *id != 0)?;
        if owner == 0
            || launch.launch_id == 0
            || launch.pid <= 1
            || launch.pid > i32::MAX as u32
            || !row.is_plugin
            || row.source_plugin.as_deref() != Some("Armada Store")
            || row.compat_tool.as_deref() != Some("lepton_armada")
            || row.steam_app_id != Some(app)
        {
            return None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !row.plugin_wrappers.empty() {
            return None;
        }
        let exe = row.exe.trim();
        let apk = Path::new(exe.strip_prefix('"').and_then(|p| p.strip_suffix('"')).unwrap_or(exe));
        if !apk.is_absolute() || !apk.extension()?.eq_ignore_ascii_case("apk") {
            return None;
        }
        // Accept the stock launch options, including the child's separate
        // data directory. Do not infer authority from arbitrary wrappers.
        let mut parts = row.launch_options.split_ascii_whitespace().peekable();
        let data = if let Some(dir) = parts.peek().copied().and_then(|p| p.strip_prefix("XDG_DATA_HOME=")) {
            parts.next();
            Path::new(dir)
        } else {
            data
        };
        if !data.is_absolute() || data.components().any(|part| part == std::path::Component::ParentDir) {
            return None;
        }
        if !matches!(
            parts.collect::<Vec<_>>().as_slice(),
            [] | ["%command%"] | ["/usr/libexec/armada/armada-game-launch", "%command%"]
        ) {
            return None;
        }
        Some(Self {
            owner,
            launch,
            app,
            shortcut: row.clone(),
            launcher: data.join("lepton-armada/tool/lepton"),
            apk: apk.to_owned(),
        })
    }

    fn matches(
        &self,
        owner: u64,
        key: egui::Id,
        current: RunningShortcut,
        resolve: impl FnOnce() -> Option<ResolvedShortcutLaunch>,
    ) -> bool {
        self.owner == owner
            && key == self.shortcut.key
            && current.launch_id == self.launch.launch_id
            && current.pid == self.launch.pid
            && current.app_id == Some(self.app)
            // A live publisher refresh can reuse the key and AppID for a
            // different launch definition while the original child is alive.
            && resolve().as_ref() == Some(&self.shortcut)
    }

    // Keep the request's serial separate from the current entry: a delayed
    // activation can arrive after both the entry and its binding were replaced.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn accepts_request(
        &self,
        state: Stop,
        requested_serial: u64,
        owner: u64,
        key: egui::Id,
        current: RunningShortcut,
        resolve: impl FnOnce() -> Option<ResolvedShortcutLaunch>,
    ) -> bool {
        requested_serial == self.launch.launch_id
            && state == Stop::Ready
            && self.matches(owner, key, current, resolve)
    }

    fn command_matches(&self, bytes: &[u8]) -> bool {
        let Some(cmd) = bytes.strip_suffix(&[0]) else { return false };
        let mut argv = cmd.split(|b| *b == 0);
        // The kernel starts the script through bash. The wrapper has exec'ed;
        // only recognize the actual script and a distinct, exact APK operand.
        argv.next().is_some()
            && argv.next() == Some(self.launcher.as_os_str().as_encoded_bytes())
            && argv.any(|a| a == self.apk.as_os_str().as_encoded_bytes())
    }
}

fn generation(stat: &str, parent: u32, pid: u32) -> Option<u64> {
    // comm can contain spaces or ')'. Fields 4, 5 and 22 follow state (3).
    let fields = stat.rsplit_once(") ")?.1.split_ascii_whitespace().collect::<Vec<_>>();
    if matches!(*fields.first()?, "X" | "Z")
        || fields.get(1)?.parse::<u32>().ok()? != parent
        || fields.get(2)?.parse::<u32>().ok()? != pid
    {
        return None;
    }
    fields.get(19)?.parse().ok().filter(|tick| *tick > 0)
}

fn handler_ready(status: &str, uid: u32) -> bool {
    let field = |name: &str| status.lines().find_map(|s| s.strip_prefix(name)).map(str::trim);
    let expected = uid.to_string();
    uid != 0
        && field("Name:") == Some("lepton")
        && field("Uid:").is_some_and(|s| s.split_ascii_whitespace().eq([expected.as_str(); 4]))
        && field("SigCgt:").and_then(|s| u64::from_str_radix(s, 16).ok()).is_some_and(|bits| bits & 2 != 0)
}

fn in_scope(cgroup: &str, app: u32, parent: u32) -> bool {
    let suffix = format!("/app-aurora-game{app}-{parent}.scope");
    cgroup.lines().any(|s| s.starts_with("0::/") && s.ends_with(&suffix))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use linux::Managed;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod linux {
    use super::*;
    use crate::builtin::library::Library;
    use i18n::t;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::Read,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };

    pub(crate) struct Managed {
        binding: Binding,
        fd: OwnedFd,
        ticks: u64,
        state: Stop,
        last_check: Option<(Instant, bool)>,
    }

    impl Managed {
        pub(crate) fn serial(&self) -> u64 {
            self.binding.launch.launch_id
        }

        pub(crate) fn register(
            child: &std::process::Child,
            owner: Option<u64>,
            row: &ResolvedShortcutLaunch,
            launch: RunningShortcut,
        ) -> Option<Self> {
            if child.id() != launch.pid {
                return None;
            }
            let base = std::env::var_os("XDG_DATA_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
            let binding = Binding::new(owner?, launch, row, &base)?;
            // SAFETY: the caller still owns the unreaped child, so its PID
            // cannot have been recycled. No PID-based fallback on error.
            let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) };
            if raw < 0 {
                return None;
            }
            // SAFETY: pidfd_open just returned a new descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
            let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).ok()?;
            let ticks = generation(&stat, std::process::id(), child.id())?;
            Some(Self { binding, fd, ticks, state: Stop::Ready, last_check: None })
        }

        fn verified(&self) -> Option<()> {
            let b = &self.binding;
            let pid = b.launch.pid;
            let dir = PathBuf::from(format!("/proc/{pid}"));
            let parent = std::process::id();
            // SAFETY: these syscalls have no arguments or preconditions.
            let (uid, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
            if uid != effective
                || !handler_ready(&fs::read_to_string(dir.join("status")).ok()?, uid)
                || !in_scope(&fs::read_to_string(dir.join("cgroup")).ok()?, b.app, parent)
                || !b.command_matches(&fs::read(dir.join("cmdline")).ok()?)
                || fs::read_link(dir.join("exe")).ok()? != fs::canonicalize("/bin/bash").ok()?
            {
                return None;
            }

            // The audited 3.3.11 launcher traps SIGINT to perform its own
            // teardown. Do not assume a different script has this contract.
            let script = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&b.launcher)
                .ok()?;
            let meta = script.metadata().ok()?;
            if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 || meta.len() != 24998 {
                return None;
            }
            let mut bytes = Vec::new();
            script.take(24999).read_to_end(&mut bytes).ok()?;
            if format!("{:x}", Sha256::digest(&bytes))
                != "b2a5af080e7f25c935b44ceb973dd8d0f8aa4bfb3196394ae138d36e9f79c2d3"
            {
                return None;
            }
            let stat = fs::read_to_string(dir.join("stat")).ok()?;
            (generation(&stat, parent, pid)? == self.ticks).then_some(())
        }
    }

    impl Library {
        /// The UI can query this every frame. A cached check is only for
        /// presentation; a request always revalidates the actual process.
        pub(crate) fn lepton_stop_target(&self, key: egui::Id, owner: u64) -> Option<u64> {
            if self.active_shortcut_owner()? != owner {
                return None;
            }
            let mut state = self.running_shortcuts.lock().ok()?;
            let current = *state.entries.get(&key)?;
            if state.entries.len() != 1 {
                return None;
            }
            let managed = state.lepton_stop.as_mut()?;
            if managed.state != Stop::Ready
                || !managed.binding.matches(owner, key, current, || self.resolve_shortcut_launch_by_key(key))
            {
                return None;
            }
            let valid = match managed.last_check {
                Some((when, ok)) if when.elapsed() < Duration::from_secs(1) => ok,
                _ => {
                    let ok = managed.verified().is_some();
                    managed.last_check = Some((Instant::now(), ok));
                    ok
                }
            };
            valid.then_some(managed.serial())
        }

        /// The serial keeps this display tied to the exact original request.
        /// A zero wait means its deadline passed without a confirmed exit.
        pub(crate) fn lepton_stop_confirmation_wait(
            &self,
            key: egui::Id,
            owner: u64,
        ) -> Option<(u64, Duration)> {
            if self.active_shortcut_owner() != Some(owner) {
                return None;
            }
            let state = self.running_shortcuts.lock().ok()?;
            let current = *state.entries.get(&key)?;
            let managed = state.lepton_stop.as_ref()?;
            let wait = managed.state.confirmation_wait(Instant::now())?;
            managed.binding.matches(owner, key, current, || self.resolve_shortcut_launch_by_key(key))
                .then_some((managed.serial(), wait))
        }

        pub(crate) fn request_lepton_stop(&mut self, key: egui::Id, owner: u64, launch_id: u64) -> Result<(), String> {
            let unavailable = || -> String { t!("Unavailable").into() };
            if self.active_shortcut_owner() != Some(owner) {
                return Err(unavailable());
            }
            let row = self.resolve_shortcut_launch_by_key(key).ok_or_else(unavailable)?;
            let mut state = self.running_shortcuts.lock().map_err(|_| unavailable())?;
            let current = *state.entries.get(&key).ok_or_else(unavailable)?;
            if state.entries.len() != 1 {
                return Err(unavailable());
            }
            let managed = state.lepton_stop.as_mut().ok_or_else(unavailable)?;
            if !managed.binding.accepts_request(managed.state, launch_id, owner, key, current, || Some(row))
                || managed.verified().is_none()
            {
                return Err(unavailable());
            }
            let fd = managed.fd.as_raw_fd();
            let sent = managed.state.send_once(Instant::now(), || {
                // SAFETY: the launch table owns this live descriptor throughout
                // the call. No fallback to a numeric PID, group or escalation.
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd,
                        libc::SIGINT,
                        std::ptr::null::<libc::siginfo_t>(),
                        0u32,
                    ) == 0
                }
            });
            // Only the existing child/group waiter can remove the entry.
            sent.then_some(()).ok_or_else(unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (RunningShortcut, ResolvedShortcutLaunch) {
        let launch = RunningShortcut { launch_id: 27, pid: 72, app_id: Some(45) };
        let row = ResolvedShortcutLaunch {
            key: egui::Id::unique("lepton-test"),
            exe: "\"/games/Test App.apk\"".into(),
            launch_options: "XDG_DATA_HOME=/tmp/test /usr/libexec/armada/armada-game-launch %command%".into(),
            start_dir: "/games".into(),
            steam_app_id: launch.app_id,
            compat_tool: Some("lepton_armada".into()),
            is_plugin: true,
            source_plugin: Some("Armada Store".into()),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            plugin_wrappers: Default::default(),
        };
        (launch, row)
    }

    #[cfg(unix)]
    #[test]
    fn lepton_stop_requires_original_shortcut_and_direct_script_operands() {
        let (launch, row) = sample();
        let bind = |row: &ResolvedShortcutLaunch| Binding::new(7, launch, row, Path::new("/data"));
        let target = bind(&row).unwrap();
        assert_eq!(target.shortcut, row);
        let matches = |owner, key, current| target.matches(owner, key, current, || Some(row.clone()));
        assert!(matches(7, row.key, launch));
        assert!(!matches(8, row.key, launch));
        assert!(!matches(7, egui::Id::unique("other"), launch));
        for stale in [
            RunningShortcut { launch_id: 28, ..launch },
            RunningShortcut { pid: 73, ..launch },
            RunningShortcut { app_id: Some(46), ..launch },
        ] {
            assert!(!matches(7, row.key, stale));
        }
        let cmd = b"/bin/bash\0/tmp/test/lepton-armada/tool/lepton\0waitforexitandrun\0--\0/games/Test App.apk\0";
        assert!(target.command_matches(cmd));
        assert!(!target.command_matches(&cmd[..cmd.len() - 1]));
        assert!(!target.command_matches(b"bash\0/fake/lepton\0/games/Test App.apk\0"));
        assert!(!target.command_matches(b"bash\0/tmp/test/lepton-armada/tool/lepton\0/other/Test App.apk\0"));
        assert!(!target.command_matches(b"bash\0-c\0/tmp/test/lepton-armada/tool/lepton\0/games/Test App.apk\0"));
        assert!(Binding::new(0, launch, &row, Path::new("/data")).is_none());
        for bad in [
            ResolvedShortcutLaunch { is_plugin: false, ..row.clone() },
            ResolvedShortcutLaunch { source_plugin: None, ..row.clone() },
            ResolvedShortcutLaunch { compat_tool: Some("other".into()), ..row.clone() },
            ResolvedShortcutLaunch { exe: "/games/Test App.exe".into(), ..row.clone() },
            ResolvedShortcutLaunch { launch_options: "arbitrary %command%".into(), ..row.clone() },
            ResolvedShortcutLaunch { launch_options: "XDG_DATA_HOME=/tmp/../etc %command%".into(), ..row.clone() },
        ] {
            assert!(bind(&bad).is_none());
        }
        let plain =
            ResolvedShortcutLaunch { launch_options: "/usr/libexec/armada/armada-game-launch %command%".into(), ..row };
        assert_eq!(bind(&plain).unwrap().launcher, Path::new("/data/lepton-armada/tool/lepton"));
    }

    #[test]
    fn w52_lepton_stop_controls_follow_the_bound_shortcut_definition() {
        let (launch, row) = sample();
        // No pidfd, platform filesystem, package or device access.
        let target = Binding {
            owner: 7,
            launch,
            app: launch.app_id.unwrap(),
            shortcut: row.clone(),
            launcher: PathBuf::from("fixture-lepton"),
            apk: PathBuf::from("fixture.apk"),
        };
        assert!(target.matches(7, row.key, launch, || Some(row.clone())));
        for refreshed in [
            ResolvedShortcutLaunch { exe: "replacement.apk".into(), ..row.clone() },
            ResolvedShortcutLaunch { start_dir: "replacement".into(), ..row.clone() },
            ResolvedShortcutLaunch { launch_options: "%command%".into(), ..row.clone() },
            ResolvedShortcutLaunch { compat_tool: None, ..row.clone() },
        ] {
            assert_eq!(refreshed.key, row.key);
            assert_eq!(refreshed.steam_app_id, launch.app_id);
            assert!(!target.matches(7, row.key, launch, || Some(refreshed)));
        }
        assert!(!target.matches(7, row.key, launch, || None));
        let restarted = RunningShortcut { launch_id: launch.launch_id + 1, ..launch };
        assert!(!target.matches(7, row.key, restarted, || panic!("stale launch must short circuit")));
    }

    #[test]
    fn lepton_stop_rejects_other_user_scope_parent_or_group() {
        let stat = format!("72 (cmd ) with spaces) S 101 72 {} 987", "0 ".repeat(16));
        assert_eq!(generation(&stat, 101, 72), Some(987));
        assert_eq!(generation(&stat, 102, 72), None);
        assert_eq!(generation(&stat, 101, 73), None);
        assert_eq!(generation("72 (lepton) S 101 72", 101, 72), None);
        let status = "Name:\tlepton\nUid:\t1000\t1000\t1000\t1000\nSigCgt:\t0000000000010002\n";
        assert!(handler_ready(status, 1000));
        assert!(!handler_ready(status, 1001));
        assert!(!handler_ready(&status.replacen("1000\t1000", "1000\t0", 1), 1000));
        assert!(!handler_ready(&status.replace("0002", "0000"), 1000));
        assert!(!handler_ready(&status.replace("lepton", "podman"), 1000));
        let scope = "0::/user.slice/app.slice/app-aurora-game45-101.scope\n";
        assert!(in_scope(scope, 45, 101));
        assert!(!in_scope(scope, 45, 102));
        assert!(!in_scope(scope, 46, 101));
        assert!(!in_scope(&scope.replace(".scope", ".scope/child"), 45, 101));
    }

    #[test]
    fn lepton_stop_sends_once_never_turns_a_request_into_exit() {
        let (launch, row) = sample();
        let mut launches = super::super::ShortcutLaunches::default();
        launches.started(row.key, launch);
        let submitted = Instant::now();
        for result in [false, true] {
            let mut state = Stop::Ready;
            assert_eq!(state.confirmation_wait(submitted), None);
            assert_eq!(state.send_once(submitted, || result), result);
            for elapsed in [Duration::ZERO, Duration::from_secs(9), STOP_CONFIRMATION_WAIT, Duration::from_secs(90)] {
                let now = submitted + elapsed;
                assert_eq!(
                    state.confirmation_wait(now),
                    result.then_some(STOP_CONFIRMATION_WAIT.saturating_sub(elapsed)),
                );
                assert!(!state.send_once(now, || panic!("duplicate stop even after timeout")));
                assert_eq!(launches.running().len(), 1);
                assert_eq!(launches.exited, None);
            }
        }
        launches.finished(row.key, launch.launch_id + 1, true);
        assert_eq!(launches.running().len(), 1);
        launches.finished(row.key, launch.launch_id, true);
        assert_eq!(launches.exited, Some(launch.launch_id));
    }

    fn replay_binding(launch: RunningShortcut, row: &ResolvedShortcutLaunch) -> Binding {
        // A synthetic bound record; no OS access and no real stop backend.
        Binding {
            owner: 7,
            launch,
            app: launch.app_id.unwrap(),
            shortcut: row.clone(),
            launcher: PathBuf::from("fixture-lepton"),
            apk: PathBuf::from("fixture.apk"),
        }
    }

    #[test]
    fn w53_lepton_stop_late_request_and_waiter_cannot_retarget_same_app_relaunch() {
        let (first, row) = sample();
        let key = row.key;
        let mut launches = super::super::ShortcutLaunches::default();
        let old_binding = replay_binding(first, &row);
        launches.started(key, first);
        let at = Instant::now();
        let mut old_stop = Stop::Ready;
        assert!(old_binding.accepts_request(old_stop, first.launch_id, 7, key, launches.entries[&key],
            || Some(row.clone())));
        assert!(old_stop.send_once(at, || true));
        launches.finished(key, first.launch_id, true);
        assert_eq!(launches.exited, Some(first.launch_id));

        // Same owner, key, definition, AppID and numeric PID. Only serial
        // distinguishes the restarted instance.
        let second = RunningShortcut { launch_id: first.launch_id + 1, ..first };
        launches.started(key, second);
        assert_eq!(launches.exited, None);
        let new_binding = replay_binding(second, &row);
        let mut new_stop = Stop::Ready;
        let mut issued = 0;
        for confirmed in [false, true] {
            launches.finished(key, first.launch_id, confirmed);
            assert_eq!(launches.entries[&key].launch_id, second.launch_id);
            assert_eq!(launches.exited, None);
            assert!(!new_binding.accepts_request(new_stop, first.launch_id, 7, key, launches.entries[&key],
                || panic!("stale action must not resolve the replacement row")));
            assert!(!old_binding.accepts_request(Stop::Ready, first.launch_id, 7, key, launches.entries[&key],
                || panic!("stale binding must not resolve the replacement row")));
            assert_eq!(new_stop.confirmation_wait(at), None);
        }

        let current = launches.entries[&key];
        assert!(new_binding.accepts_request(new_stop, second.launch_id, 7, key, current, || Some(row.clone())));
        assert!(new_stop.send_once(at, || { issued += 1; true }));
        let late = at + STOP_CONFIRMATION_WAIT;
        assert_eq!(new_stop.confirmation_wait(late), Some(Duration::ZERO));
        assert!(!new_binding.accepts_request(new_stop, second.launch_id, 7, key, current,
            || panic!("timed-out duplicate must not resolve the row")));
        assert!(!new_stop.send_once(late, || panic!("timed-out duplicate must not send")));
        assert_eq!(issued, 1);
        assert_eq!(launches.exited, None);
        launches.finished(key, second.launch_id, true);
        assert_eq!(launches.exited, Some(second.launch_id));
    }

    #[test]
    fn w53_lepton_stop_unconfirmed_close_and_failed_request_do_not_leave_receipts() {
        let (first, row) = sample();
        let key = row.key;
        let mut launches = super::super::ShortcutLaunches::default();
        let at = Instant::now();
        launches.started(key, first);
        let binding = replay_binding(first, &row);
        let mut stop = Stop::Ready;
        assert!(!binding.accepts_request(stop, first.launch_id, 8, key, launches.entries[&key],
            || panic!("other owner must not resolve the row")));
        assert!(!binding.accepts_request(stop, first.launch_id, 7, key, launches.entries[&key], || None));
        assert_eq!(stop.confirmation_wait(at), None);
        assert_eq!(launches.exited, None);

        assert!(binding.accepts_request(stop, first.launch_id, 7, key, launches.entries[&key],
            || Some(row.clone())));
        let mut attempted = 0;
        assert!(!stop.send_once(at, || { attempted += 1; false }));
        assert!(!binding.accepts_request(stop, first.launch_id, 7, key, launches.entries[&key],
            || panic!("failed request cannot be retried on this instance")));
        assert!(!stop.send_once(at, || panic!("failed attempt cannot send twice")));
        assert_eq!(attempted, 1);
        assert_eq!(launches.exited, None);

        // An unconfirmed waiter completion is not an exit receipt, even when
        // it removes the exact original instance. There is no Stop undo API.
        launches.finished(key, first.launch_id, false);
        assert!(launches.running().is_empty());
        assert_eq!(launches.exited, None);
        let second = RunningShortcut { launch_id: first.launch_id + 1, ..first };
        launches.started(key, second);
        let fresh = replay_binding(second, &row);
        let current = launches.entries[&key];
        assert!(fresh.accepts_request(Stop::Ready, second.launch_id, 7, key, current, || Some(row.clone())));
        assert!(!fresh.accepts_request(Stop::Ready, first.launch_id, 7, key, current,
            || panic!("late action after unconfirmed close must stay retired")));
    }

    #[test]
    fn w53_m49u_lepton_exit_race_keeps_the_other_app_and_allows_fresh_restart() {
        // The first child dies during a Stop transition. The other shortcut
        // can register either side of that waiter callback. A stale action or
        // waiter cannot attach to the remaining entry or a restarted original
        // with the same PID. An unrelated live entry is not an exit.
        for confirmed in [false, true] {
            for other_registers_first in [false, true] {
                let (first, row) = sample();
                let (owner, at) = (7, Instant::now());
                let key = row.key;
                let peer = RunningShortcut { launch_id: first.launch_id + 1, pid: first.pid + 1, app_id: Some(46) };
                let peer_row = ResolvedShortcutLaunch {
                    key: egui::Id::unique("other Lepton app"),
                    steam_app_id: peer.app_id,
                    exe: "peer.apk".into(),
                    ..row.clone()
                };
                let first_binding = replay_binding(first, &row);
                let peer_binding = replay_binding(peer, &peer_row);
                let mut launches = super::super::ShortcutLaunches::default();
                let mut first_stop = Stop::Ready;
                let mut issued = Vec::new();

                launches.started(key, first);
                assert!(first_binding.accepts_request(first_stop, first.launch_id, owner, key,
                    launches.entries[&key], || Some(row.clone())));
                assert!(first_stop.send_once(at, || { issued.push(first.launch_id); true }));
                assert_eq!(first_stop.confirmation_wait(at), Some(STOP_CONFIRMATION_WAIT));
                assert_eq!(launches.exited, None);

                if other_registers_first {
                    launches.started(peer_row.key, peer);
                }
                launches.finished(key, first.launch_id, confirmed);
                assert_eq!(launches.exited, (confirmed && !other_registers_first).then_some(first.launch_id));
                if !other_registers_first {
                    launches.started(peer_row.key, peer);
                }

                let now_peer = launches.entries[&peer_row.key];
                assert!(!peer_binding.accepts_request(Stop::Ready, first.launch_id, owner,
                    peer_row.key, now_peer, || panic!("retired action must not resolve the live peer")));
                assert!(!first_binding.accepts_request(Stop::Ready, first.launch_id, owner,
                    peer_row.key, now_peer, || panic!("stale binding must not resolve another app")));
                launches.finished(peer_row.key, first.launch_id, true);
                assert_eq!(launches.running().iter().map(|entry| entry.launch_id).collect::<Vec<_>>(),
                    [peer.launch_id]);
                assert_eq!(launches.exited, None);

                // The other app finishes without any stop issued by the old
                // action. The original row can start again with a fresh serial.
                launches.finished(peer_row.key, peer.launch_id, true);
                let next = RunningShortcut { launch_id: first.launch_id + 2, ..first };
                launches.started(key, next);
                let next_binding = replay_binding(next, &row);
                launches.finished(key, first.launch_id, confirmed);
                let current = launches.entries[&key];
                assert_eq!(launches.exited, None);
                assert!(!next_binding.accepts_request(Stop::Ready, first.launch_id, owner, key,
                    current, || panic!("old request must stay retired after restart")));
                let mut next_stop = Stop::Ready;
                assert!(next_binding.accepts_request(next_stop, next.launch_id, owner, key,
                    current, || Some(row.clone())));
                assert!(next_stop.send_once(at, || { issued.push(next.launch_id); true }));
                assert_eq!(issued, [first.launch_id, next.launch_id]);
            }
        }
    }
}
