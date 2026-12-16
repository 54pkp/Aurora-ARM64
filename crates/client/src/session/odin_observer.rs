//! Only for the launcher's private Sway session. Run in the existing
//! blocking game waiter, never on the session loop. No process-list scan.
use super::{
    AppId, LaunchTx, LaunchUpdate, odin_stop,
    odin_tracking::{Change, Leader, Scope, State, Views, Windows, owned_path, populated},
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

const UNAVAILABLE: &str = "Cannot verify this game's private display or launch scope.";
const BUSY: &str = "The previous launch is still closing. Try again in a moment.";

// External waiters can outlive their login. Never give those callbacks
// the desktop sink. The FIFO belongs to one login, and a weak reference
// identifies the exact run even if the same title has already restarted.
pub(super) struct Receipt {
    run: std::sync::Weak<AtomicBool>,
    event: Box<crate::Event>,
}

impl Receipt {
    pub(super) fn route(app_id: AppId, run: &std::sync::Arc<AtomicBool>, tx: LaunchTx) -> crate::Sink {
        let run = std::sync::Arc::downgrade(run);
        std::sync::Arc::new(move |event| {
            let receipt = Self { run: run.clone(), event: Box::new(event) };
            let _ = tx.send((app_id, LaunchUpdate::Observed(receipt)));
        })
    }

    pub(super) fn take_for(self, current: Option<&std::sync::Arc<AtomicBool>>) -> Option<crate::Event> {
        self.run.ptr_eq(&std::sync::Arc::downgrade(current?)).then_some(*self.event)
    }
}

// A failed observation ends preparation only. GameStopped would also
// trigger post-play actions. A global Error alone can leave the spinner
// up while another title is playing, or dismiss a newer preparation.
pub(super) fn report_unverified(
    app_id: AppId,
    relaunch: bool,
    superseded: bool,
    failure: Option<&'static str>,
    mut emit: impl FnMut(crate::Event),
) {
    emit(crate::Event::LaunchCancelled { app_id });
    if superseded {
        return;
    }
    if relaunch {
        emit(crate::Event::RelaunchForSteamDrm { app_id });
    } else {
        emit(crate::Event::Error(failure.unwrap_or("Game launch could not be verified.").into()));
    }
}

/// Clean exit (status 0) after real active runtime without a verified game
/// window: clear preparation state without emitting a false-positive error toast.
pub(super) fn report_clean_unverified(
    app_id: AppId,
    relaunch: bool,
    superseded: bool,
    mut emit: impl FnMut(crate::Event),
) {
    emit(crate::Event::LaunchCancelled { app_id });
    if !superseded && relaunch {
        emit(crate::Event::RelaunchForSteamDrm { app_id });
    }
}

pub(super) struct Probe {
    app_id: AppId,
    unit: String,
    dir: PathBuf,
    identity: Option<(u64, u64)>,
    socket: PathBuf,
    sway: i32,
    uid: u32,
    views: Views,
}

// Views::inspect replaces its remembered surface keys. A hand-off while
// GET_TREE was in flight must not forget them, even for an empty reply.
fn verified_reply<T>(before: Scope, after: Scope, reply: T) -> Option<T> {
    (before != Scope::Unknown && before == after).then_some(reply)
}

/// Polling interval for the launch observer. Keep initial pre-start polling
/// tight through FEX/Proton startup so transient fullscreen transitions cannot
/// slip between polls, then relax to 1s once the game is verified and running.
fn poll_delay_ms(unknown: bool, started: bool, scope: Scope, elapsed: Duration) -> u64 {
    if unknown || (started && scope == Scope::Active) {
        1000
    } else if scope == Scope::Empty || (!started && elapsed < Duration::from_secs(15)) {
        100
    } else if !started {
        200
    } else {
        400
    }
}

impl Probe {
    /// Called before spawn. Do not adopt a previous launch of the same title.
    pub(super) fn prepare(app_id: AppId) -> Result<Option<Self>, &'static str> {
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var_os("AURORA_SWAY_PID").is_none()
            || env::var_os("AURORA_ISOLATED_PROBE").is_some()
            || env::var_os("AURORA_WAYLAND_PROBE").is_some()
        {
            return Ok(None);
        }
        let socket = PathBuf::from(env::var_os("SWAYSOCK").ok_or(UNAVAILABLE)?);
        let sway = env::var("AURORA_SWAY_PID")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&p| p > 1)
            .ok_or(UNAVAILABLE)?;
        if app_id == 0
            || !socket.is_absolute()
            || !Path::new("/usr/bin/systemd-run").is_file()
            || !env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
        {
            return Err(UNAVAILABLE);
        }
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        let unit = format!("app-aurora-game{app_id}-{}.scope", std::process::id());
        // systemd-run --user --scope uses app.slice. The child's actual
        // unified hierarchy, when observed, takes precedence over this hint.
        let dir = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice")).join(&unit);
        match fs::symlink_metadata(&dir) {
            Ok(_) => return Err(BUSY),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(UNAVAILABLE),
        }
        Ok(Some(Self {
            app_id,
            unit,
            dir,
            identity: None,
            socket,
            sway,
            uid,
            views: Views::default(),
        }))
    }

    fn scope(&mut self, live_child: Option<u32>) -> Scope {
        if self.identity.is_none()
            && let Some(pid) = live_child
            && let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/cgroup"))
            && let Some(path) = owned_path(&raw, &self.unit)
        {
            self.dir = Path::new("/sys/fs/cgroup").join(path);
        }
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) if meta.is_dir() => {
                let id = (meta.dev(), meta.ino());
                if *self.identity.get_or_insert(id) != id {
                    return Scope::Unknown;
                }
                fs::read_to_string(self.dir.join("cgroup.events")).map_or(Scope::Unknown, |text| populated(&text))
            }
            // --collect removes empty scopes. Loss of access to the
            // hierarchy is not evidence that a specific unit disappeared.
            Err(e)
                if e.kind() == ErrorKind::NotFound
                    && self.dir.parent().is_some_and(|p| {
                        let alive =
                            |dir: &Path| fs::read_to_string(dir.join("cgroup.events")).is_ok_and(|s| populated(&s) != Scope::Unknown);
                        alive(p)
                            || (p.ends_with("app.slice")
                                && fs::symlink_metadata(p).is_err_and(|e| e.kind() == ErrorKind::NotFound)
                                && p.parent().is_some_and(alive))
                    }) =>
            {
                Scope::Empty
            }
            _ => Scope::Unknown,
        }
    }

    async fn tree(&self) -> io::Result<Value> {
        let mut socket = UnixStream::connect(&self.socket).await?;
        let peer = socket.peer_cred()?;
        if peer.pid() != Some(self.sway) || peer.uid() != self.uid {
            return Err(ErrorKind::PermissionDenied.into());
        }
        // Read-only GET_TREE. No commands, focus changes or user-facing data.
        let mut header = [0u8; 14];
        header[..6].copy_from_slice(b"i3-ipc");
        header[10..].copy_from_slice(&4u32.to_ne_bytes());
        socket.write_all(&header).await?;
        socket.read_exact(&mut header).await?;
        let len = u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize;
        if &header[..6] != b"i3-ipc" || header[10..] != 4u32.to_ne_bytes() || len > 2 * 1024 * 1024 {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; len];
        socket.read_exact(&mut bytes).await?;
        serde_json::from_slice(&bytes).map_err(|_| ErrorKind::InvalidData.into())
    }

    fn windows(&mut self, scope: Scope, leader: Leader, group: &impl Fn(u32, &str, &str) -> Option<PathBuf>) -> Option<Windows> {
        if scope == Scope::Empty && !self.views.known() {
            // No IPC is needed here. After reaping, the very first empty
            // read can end a cancelled launch. Reject a racing hand-off.
            return if matches!(leader, Leader::Exited(_)) {
                verified_reply(scope, self.scope(None), Windows::Empty)
            } else {
                Some(Windows::Empty)
            };
        }
        let members = if scope == Scope::Active {
            let text = fs::read_to_string(self.dir.join("cgroup.procs")).ok()?;
            text.lines().map(str::parse::<u32>).collect::<Result<BTreeSet<_>, _>>().ok()?
        } else {
            BTreeSet::new()
        };
        let tree = tokio::runtime::Handle::current()
            .block_on(async { tokio::time::timeout(Duration::from_millis(500), self.tree()).await })
            .ok()?
            .ok()?;
        let tree = verified_reply(scope, self.scope(None), tree)?;
        Some(self.views.inspect_for_app(self.app_id, &tree, &members, |pid| {
            // Recheck membership after the IPC round trip. Only inspect
            // the comm of a candidate from this specific game's cgroup.
            let path = PathBuf::from(format!("/proc/{pid}"));
            let Ok(name) = fs::read_to_string(path.join("comm")) else {
                return false;
            };
            let Ok(raw) = fs::read_to_string(path.join("cgroup")) else {
                return false;
            };
            path.metadata().is_ok_and(|m| m.uid() == self.uid)
                && group(pid, &raw, &self.unit).as_deref() == Some(self.dir.as_path())
                && !["conhost.exe", "wineconsole.exe", "wineboot.exe", "systemd-run"]
                    .iter()
                    .any(|s| name.trim_end().eq_ignore_ascii_case(s))
        }))
    }

    pub(super) fn wait(self, child: Child, stop: &AtomicBool, tx: &LaunchTx) {
        self.wait_with(child, stop, tx, |_, raw, unit| {
            owned_path(raw, unit).map(|p| Path::new("/sys/fs/cgroup").join(p))
        });
    }

    // Only the procfs-to-cgroup mapping for a window is substituted in
    // tests. The process, IPC credentials, pinned identity and FIFO are real.
    fn wait_with(mut self, mut child: Child, stop: &AtomicBool, tx: &LaunchTx, group: impl Fn(u32, &str, &str) -> Option<PathBuf>) {
        let start = Instant::now();
        let mut state = State::default();
        let mut warned = false;
        let mut leader = Leader::Live;
        let app_id = self.app_id;
        let mut owned = None;
        while !tx.is_closed() {
            let mut just_exited = false;
            if !matches!(leader, Leader::Exited(_)) {
                let status = if state.started() {
                    child.wait().map(Some)
                } else {
                    child.try_wait()
                };
                leader = match status {
                    Ok(Some(status)) => {
                        just_exited = true;
                        tracing::info!(app_id, code = ?status.code(), success = status.success(), "private launcher exited");
                        if tx.send((app_id, LaunchUpdate::LeaderExited(child.id()))).is_err() {
                            return;
                        }
                        Leader::Exited(status.code())
                    }
                    Ok(None) => Leader::Live,
                    Err(_) => Leader::Unknown,
                };
            }
            let scope = self.scope((leader == Leader::Live).then_some(child.id()));
            // Piggyback on the existing launch observation. A live and
            // unreaped Child cannot have its PID recycled. Never mint a
            // stop capability from the fallback unit path alone.
            if !state.started() && owned.is_none() && leader == Leader::Live && scope == Scope::Active {
                owned = odin_stop::Scope::capture(&child, app_id, self.sway);
            }
            let windows = match scope {
                Scope::Unknown => Windows::Unknown,
                // Once confirmed the kernel owns liveness. Do not query
                // Sway every second while a detached game is running.
                Scope::Active if state.started() && !just_exited => Windows::Other,
                _ => self.windows(scope, leader, &group).unwrap_or(Windows::Unknown),
            };
            // A positive start also needs the original check after the
            // individual window ownership reads.
            let scope = if windows == Windows::Game && self.scope(None) != Scope::Active {
                Scope::Unknown
            } else {
                scope
            };
            let cancelled = stop.load(Ordering::Acquire);
            let unknown = leader == Leader::Unknown || scope == Scope::Unknown || windows == Windows::Unknown;
            if unknown && !warned {
                tracing::warn!(app_id, "game ownership unavailable; deferring launch or exit");
            }
            warned = unknown;
            match state.observe(start.elapsed(), leader, scope, windows, cancelled) {
                Some(Change::Started) => {
                    let target = owned.take().filter(|scope| scope.matches(&self.dir, self.identity));
                    if tx.send((app_id, LaunchUpdate::Started(target))).is_err() {
                        break;
                    }
                    if leader == Leader::Live {
                        continue;
                    }
                }
                Some(Change::Stopped) => {
                    let _ = tx.send((app_id, LaunchUpdate::Exited(None)));
                    return;
                }
                Some(Change::CleanExit) => {
                    tracing::info!(
                        app_id,
                        elapsed_secs = start.elapsed().as_secs(),
                        "launcher exited cleanly after runtime without a verified game window; suppressing error toast"
                    );
                    let _ = tx.send((app_id, LaunchUpdate::CleanExit));
                    return;
                }
                Some(Change::Failed(code)) => {
                    tracing::warn!(app_id, ?code, "launcher closed before a game window was verified");
                    let reason = if cancelled {
                        "Game launch cancelled."
                    } else {
                        "The launcher exited before a game window could be verified."
                    };
                    let _ = tx.send((app_id, LaunchUpdate::Failed(reason)));
                    return;
                }
                None => {}
            }
            let delay = poll_delay_ms(unknown, state.started(), scope, start.elapsed());
            std::thread::sleep(Duration::from_millis(delay));
        }
        // If the account session went away first, retain normal child
        // reaping without reporting anything to a new login.
        if !matches!(leader, Leader::Exited(_)) {
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod receipts {
    use super::{report_clean_unverified, report_unverified};
    use crate::{Event, State};

    #[test]
    fn unverified_exit_ends_only_its_preparation() {
        let mut state = State::default();
        state.apply(&Event::GameStarted { app_id: 1 });
        state.apply(&Event::GameLaunching { app_id: 2 });
        report_unverified(2, false, false, Some("failed"), |event| state.apply(&event));
        assert_eq!(state.launching, None);
        assert_eq!(state.playing, Some(1));
        assert_eq!(state.last_error.as_deref(), Some("failed"));
    }

    #[test]
    fn late_failure_does_not_cancel_the_next_title() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 2 });
        state.apply(&Event::GameLaunching { app_id: 3 });
        report_unverified(2, false, true, Some("late"), |event| state.apply(&event));
        assert_eq!(state.launching, Some(3));
        assert!(state.last_error.is_none());
    }

    #[test]
    fn superseded_exit_cannot_prompt_a_stale_relaunch() {
        let mut events = Vec::new();
        report_unverified(2, true, true, None, |event| events.push(event));
        assert!(matches!(events.as_slice(), [Event::LaunchCancelled { app_id: 2 }]));
    }

    #[test]
    fn unverified_exit_clears_preparation_before_the_relaunch_prompt() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 2 });
        let mut prompts = 0;
        report_unverified(2, true, false, None, |event| {
            if matches!(event, Event::RelaunchForSteamDrm { app_id: 2 }) {
                assert_eq!(state.launching, None);
                prompts += 1;
            }
            state.apply(&event);
        });
        assert_eq!(prompts, 1);
        assert!(state.last_error.is_none());
    }

    #[test]
    fn clean_unverified_exit_clears_preparation_without_emitting_error_toast() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 553420 });
        report_clean_unverified(553420, false, false, |event| state.apply(&event));
        assert_eq!(state.launching, None);
        assert!(state.last_error.is_none());

        let mut events = Vec::new();
        report_clean_unverified(553420, true, false, |event| events.push(event));
        assert!(matches!(
            events.as_slice(),
            [Event::LaunchCancelled { app_id: 553420 }, Event::RelaunchForSteamDrm { app_id: 553420 }]
        ));

        let mut superseded_events = Vec::new();
        report_clean_unverified(553420, true, true, |event| superseded_events.push(event));
        assert!(matches!(superseded_events.as_slice(), [Event::LaunchCancelled { app_id: 553420 }]));
    }
}

#[cfg(test)]
mod scope_edges {
    use super::*;

    #[test]
    fn stale_empty_tree_cannot_finish_a_handoff_or_cancel_a_replacement() {
        let exited = Leader::Exited(Some(17));
        for after in [Scope::Unknown, Scope::Active] {
            let mut state = State::default();
            let stale = verified_reply(Scope::Empty, after, Windows::Empty).unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::ZERO, exited, Scope::Empty, stale, true), None);
            assert_eq!(state.observe(Duration::ZERO, exited, Scope::Empty, Windows::Empty, true), Some(Change::Failed(Some(17))));
        }
    }

    #[test]
    fn stale_empty_tree_preserves_a_detached_games_last_surface() {
        let mut state = State::default();
        let mut views = Views::default();
        let tree = serde_json::json!({"type":"root","nodes":[{
            "type":"con","id":39,"pid":242,"shell":"xdg_shell","fullscreen_mode":1
        }]});
        let empty = serde_json::json!({"type":"root","nodes":[]});
        let leader = Leader::Exited(Some(0));
        let live = views.inspect(&tree, &BTreeSet::from([242]), |_| true);
        assert_eq!(state.observe(Duration::ZERO, leader, Scope::Active, live, false), Some(Change::Started));

        // The launcher has already exited. Discard a stale reply without
        // consuming the only key that can keep the final surface alive.
        for after in [Scope::Active, Scope::Unknown] {
            let result = verified_reply(Scope::Empty, after, &empty)
                .map(|reply| views.inspect(reply, &BTreeSet::new(), |_| false))
                .unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::from_secs(1), leader, Scope::Empty, result, false), None);
            assert!(views.known());
        }
        let retained = views.inspect(&tree, &BTreeSet::new(), |_| false);
        assert_eq!(retained, Windows::Other);
        assert_eq!(state.observe(Duration::from_secs(2), leader, Scope::Empty, retained, false), None);
        let gone = views.inspect(&empty, &BTreeSet::new(), |_| false);
        assert_eq!(state.observe(Duration::from_secs(3), leader, Scope::Empty, gone, false), None);
        assert_eq!(state.observe(Duration::from_secs(4), leader, Scope::Empty, gone, false), Some(Change::Stopped));
        assert_eq!(state.observe(Duration::from_secs(5), leader, Scope::Empty, gone, false), None);
    }

    #[test]
    fn exit_quiet_time_restarts_after_a_scope_change() {
        let mut state = State::default();
        let exited = Leader::Exited(None);
        let game = verified_reply(Scope::Active, Scope::Unknown, Windows::Game).unwrap_or(Windows::Unknown);
        assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, game, false), None);
        assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Game, false), Some(Change::Started));
        for (ms, after, expected) in [
            (0, Scope::Empty, None),
            (300, Scope::Active, None),
            (400, Scope::Empty, None),
            (650, Scope::Empty, Some(Change::Stopped)),
        ] {
            let checked = verified_reply(Scope::Empty, after, Windows::Empty).unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::from_millis(ms), exited, Scope::Empty, checked, false), expected);
        }
    }

    #[test]
    fn initial_observation_cadence_stays_tight_until_game_is_verified() {
        assert_eq!(poll_delay_ms(false, false, Scope::Active, Duration::from_secs(0)), 100);
        assert_eq!(poll_delay_ms(false, false, Scope::Active, Duration::from_secs(14)), 100);
        assert_eq!(poll_delay_ms(false, false, Scope::Active, Duration::from_secs(15)), 200);
        assert_eq!(poll_delay_ms(false, false, Scope::Empty, Duration::from_secs(20)), 100);
        assert_eq!(poll_delay_ms(false, true, Scope::Active, Duration::from_secs(2)), 1000);
        assert_eq!(poll_delay_ms(true, false, Scope::Unknown, Duration::from_secs(1)), 1000);
    }
}

#[cfg(test)]
mod waiter_receipts {
    use super::{LaunchUpdate, Receipt};
    use crate::Event;
    use std::sync::{Arc, atomic::AtomicBool};
    use tokio::sync::mpsc;

    #[test]
    fn old_waiter_cannot_reopen_a_retired_game_or_overwrite_a_retry() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let old = Arc::new(AtomicBool::new(false));
        let retry = Arc::new(AtomicBool::new(false));
        let post = Receipt::route(7, &old, tx);
        post(Event::GameStarted { app_id: 7 });
        post(Event::Error("late".into()));
        post(Event::GameStarted { app_id: 7 });
        let mut next = || match rx.try_recv().unwrap() {
            (7, LaunchUpdate::Observed(receipt)) => receipt,
            _ => panic!("unexpected waiter message"),
        };
        assert!(matches!(next().take_for(Some(&old)), Some(Event::GameStarted { app_id: 7 })));
        assert!(next().take_for(Some(&retry)).is_none());
        assert!(next().take_for(None).is_none());
    }

    #[test]
    fn closing_the_login_discards_even_a_queued_start() {
        let (tx, rx) = mpsc::unbounded_channel();
        let run = Arc::new(AtomicBool::new(false));
        let post = Receipt::route(7, &run, tx);
        post(Event::GameStarted { app_id: 7 });
        drop(rx);
        post(Event::Error("closed".into()));
        drop(run);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let new_run = Arc::new(AtomicBool::new(false));
        let current = Receipt::route(7, &new_run, tx);
        post(Event::GameStarted { app_id: 7 });
        assert!(rx.try_recv().is_err());
        current(Event::GameStarted { app_id: 7 });
        assert!(matches!(rx.try_recv(), Ok((7, LaunchUpdate::Observed(_)))));
    }
}

#[cfg(test)]
mod integration;
