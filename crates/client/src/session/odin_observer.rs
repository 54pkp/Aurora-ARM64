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

    fn windows(&mut self, scope: Scope, group: &impl Fn(u32, &str, &str) -> Option<PathBuf>) -> Option<Windows> {
        if scope == Scope::Empty && !self.views.known() {
            return Some(Windows::Empty);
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
        Some(self.views.inspect(&tree, &members, |pid| {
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
                _ => self.windows(scope, &group).unwrap_or(Windows::Unknown),
            };
            // Sway may respond after the launching scope has disappeared or
            // been replaced. Never confirm a different incarnation.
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
            let delay = if unknown || (state.started() && scope == Scope::Active) {
                1000
            } else if scope == Scope::Empty || start.elapsed() < Duration::from_secs(5) {
                100
            } else {
                400
            };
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
mod integration;
