//! Observe the official Linux client's reaper without treating prerequisites
//! (or the registry's provisional Running flag) as a successfully started game.
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    Other,
    Busy, // A same-user reaper we cannot attribute to this request.
    Installer,
    Game,
}

fn classify(cmdline: &[u8], app: &[u8]) -> Launch {
    let mut args = cmdline.split(|&c| c == 0);
    let name = args.next().unwrap_or_default().rsplit(|&c| c == b'/').next();
    if name != Some(b"reaper".as_slice()) || args.next() != Some(b"SteamLaunch".as_slice()) {
        return Launch::Other;
    }
    let (mut found, mut setup) = (false, false);
    while let Some(arg) = args.next() {
        if arg == b"--" {
            if args.next().is_none_or(|program| program.is_empty()) {
                return Launch::Other;
            }
            return match (found, setup) {
                (true, true) => Launch::Installer,
                (true, false) => Launch::Game,
                _ => Launch::Other,
            };
        }
        if arg.starts_with(b"AppId=") {
            if found || arg != app {
                return Launch::Other;
            }
            found = true;
        }
        setup |= arg == b"Install" || arg.starts_with(b"Install=") && arg != b"Install=0";
    }
    // A partial read, or a malformed wrapper without a command separator.
    Launch::Other
}

#[derive(Default)]
struct Watch {
    seen: bool,
    absent: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Wait,
    Started,
    Finished,
}

impl Watch {
    fn sample(&mut self, now: Instant, launch: Option<Launch>) -> Action {
        match launch {
            Some(Launch::Game) => {
                self.absent = None;
                if !std::mem::replace(&mut self.seen, true) {
                    return Action::Started;
                }
            }
            Some(Launch::Other | Launch::Busy) if self.seen => {
                // A launcher can temporarily disappear during a process handoff.
                let since = *self.absent.get_or_insert(now);
                if now.saturating_duration_since(since) >= Duration::from_secs(2) {
                    return Action::Finished;
                }
            }
            // A failed /proc snapshot cannot be used to close a user's client.
            _ => self.absent = None,
        }
        Action::Wait
    }
}

fn process_start(stat: &str) -> Option<u64> {
    let mut fields = stat.rsplit_once(") ")?.1.split_ascii_whitespace();
    match fields.next()? {
        "Z" | "X" | "x" => None,
        _ => fields.nth(18)?.parse().ok(),
    }
}

// Do not confuse a denied/malformed proc record with proof of process exit.
fn instance_ended(birth: u64, stat: std::io::Result<String>) -> bool {
    match stat {
        Ok(s) => match process_start(&s) {
            Some(now) => now != birth,
            None => matches!(s.rsplit_once(") ").and_then(|(_, rest)| rest.split_ascii_whitespace().next()), Some("Z" | "X" | "x")),
        },
        Err(e) => e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH),
    }
}

pub(super) fn live_start(pid: u32) -> Option<u64> {
    process_start(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

pub(super) fn client() -> Option<(u32, u64)> {
    let pid = super::win::steam_pid_file()?;
    if !super::win::is_steam_process(pid) {
        return None;
    }
    Some((pid, live_start(pid)?))
}

fn probe(pid: u32, app: &[u8], uid: u32) -> std::io::Result<Launch> {
    let path = std::path::PathBuf::from(format!("/proc/{pid}"));
    // Read only same-user reaper launch records. No arguments are logged.
    if path.metadata()?.uid() != uid || std::fs::read(path.join("comm"))? != b"reaper\n" {
        return Ok(Launch::Other);
    }
    let mut head = [0; 2048];
    let len = std::fs::File::open(path.join("cmdline"))?.read(&mut head)?;
    Ok(match classify(&head[..len], app) {
        Launch::Other => Launch::Busy,
        launch => launch,
    })
}

// A disappearing proc entry is normal. Permission and I/O errors, however,
// must never count toward the interval proving the game has exited.
fn merge(old: Option<Launch>, item: std::io::Result<Launch>) -> Option<Launch> {
    match item {
        Ok(Launch::Game) => Some(Launch::Game),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => old,
        Err(_) => None,
        Ok(Launch::Installer) if old.is_some() => Some(Launch::Installer),
        Ok(Launch::Busy) if old == Some(Launch::Other) => Some(Launch::Busy),
        _ => old,
    }
}

fn may_close(last: Option<Launch>, owner: Option<(u32, u64)>, live: Option<(u32, u64)>) -> bool {
    last == Some(Launch::Other) && owner.is_some() && live == owner
}

fn observe(app: &[u8], uid: u32, current: &mut Option<u32>) -> Option<Launch> {
    // Once the game starts, a single proc entry is enough on the normal path.
    if current.is_some_and(|pid| matches!(probe(pid, app, uid), Ok(Launch::Game))) {
        return Some(Launch::Game);
    }
    *current = None;
    let mut observed = Some(Launch::Other);
    for row in std::fs::read_dir("/proc").ok()? {
        let row = row.ok()?;
        let Some(pid) = row.file_name().to_str().and_then(|id| id.parse().ok()) else { continue };
        observed = merge(observed, probe(pid, app, uid));
        if observed == Some(Launch::Game) {
            *current = Some(pid);
            break;
        }
    }
    observed
}

/// One fresh scan on explicit confirmation. An unreadable snapshot, another
/// reaper, or a replaced client must veto this global request.
pub(super) fn still_idle(app_id: model::AppId, owner: (u32, u64)) -> bool {
    if client() != Some(owner) { return false; }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let observed = observe(format!("AppId={app_id}").as_bytes(), uid, &mut None);
    may_close(observed, Some(owner), client())
}

/// An idle reaper snapshot only allows us to offer an exit review. It says
/// nothing about pending uploads, conflicts or whether the title screen loaded.
/// Return whether the same client instance is still present. The caller
/// separately verifies that Aurora originally started it.
pub(super) fn follow(app_id: model::AppId, owner: Option<(u32, u64)>, started: impl FnOnce()) -> Result<bool, String> {
    let app = format!("AppId={app_id}");
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut watch = Watch::default();
    let mut current = None;
    let mut started = Some(started);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut client_gone = None;
    // Identity for observation only; never grants permission to close Steam.
    let watched_client = owner.or_else(client);
    let mut last_game = None;
    let mut unreadable_since = None;
    let mut setup_reported = false;
    loop {
        let observed = observe(app.as_bytes(), uid, &mut current);
        let now = Instant::now();
        if observed == Some(Launch::Game) {
            if let Some(pid) = current
                && last_game.is_none_or(|(last, _)| pid != last)
            {
                last_game = live_start(pid).map(|birth| (pid, birth));
            }
        }
        if watch.seen && observed.is_none() {
            let since = *unreadable_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= Duration::from_secs(15)
                && let (Some(client), Some(game)) = (watched_client, last_game)
                // Do not treat an unmounted/inaccessible procfs as mass exits.
                && live_start(std::process::id()).is_some()
                && [client, game].iter().all(|(pid, birth)| instance_ended(*birth, std::fs::read_to_string(format!("/proc/{pid}/stat"))))
            {
                return Err("Lost contact with the original Steam client and game launcher. Check whether the game is still running; Aurora did not close Steam.".into());
            }
        } else {
            unreadable_since = None;
        }
        if observed == Some(Launch::Installer) && !setup_reported {
            tracing::info!("Steam is installing prerequisites; waiting for the game");
            setup_reported = true;
        }
        match watch.sample(now, observed) {
            Action::Started => {
                tracing::info!("Steam game launch observed");
                if let Some(notify) = started.take() {
                    notify();
                }
            }
            Action::Finished => return Ok(may_close(observed, owner, client())),
            Action::Wait => {}
        }
        if !watch.seen {
            // Prefer the lightweight PID file over parsing registry.vdf every tick.
            if client().is_some() || super::steam_running() {
                client_gone = None;
            } else if now.duration_since(*client_gone.get_or_insert(now)) >= Duration::from_secs(5) {
                return Err("Steam didn't start the game. Check the Steam window for a message.".into());
            }
            if now >= deadline {
                return Err("Steam didn't start the game. Check the Steam window for a message.".into());
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_and_user_arguments_are_not_game_sessions() {
        let id = b"AppId=42";
        for argv in [
            &b"/steam/reaper\0SteamLaunch\0AppId=42\0Install=1\0--\0run\0"[..],
            b"reaper\0SteamLaunch\0Install=1\0AppId=42\0--\0run\0",
        ] {
            assert_eq!(classify(argv, id), Launch::Installer);
        }
        for argv in [
            &b"reaper\0SteamLaunch\0AppId=420\0--\0run\0"[..],
            b"reaper\0SteamLaunch\0AppId=42\0AppId=5\0--\0run\0",
            b"reaper\0SteamLaunch\0AppId=42\0",
            b"reaper\0SteamLaunch\0AppId=42\0--",
            b"reaper\0SteamLaunch\0AppId=42\0--\0",
            b"other\0SteamLaunch\0AppId=42\0--\0run\0",
            b"reaper\0SteamLaunch\0--\0AppId=42\0",
        ] {
            assert_eq!(classify(argv, id), Launch::Other);
        }
        assert_eq!(classify(b"/steam/reaper\0SteamLaunch\0AppId=42\0--\0run\0Install=1\0", id), Launch::Game);
        assert_eq!(classify(b"reaper\0SteamLaunch\0AppId=42\0Install=0\0--\0run\0", id), Launch::Game);
    }

    #[test]
    fn prerequisite_exit_cloud_sync_and_confirmation_still_wait_for_the_game() {
        let mut w = Watch::default();
        let start = Instant::now();
        let mut tick = |s, task| w.sample(start + Duration::from_secs(s), task);
        assert_eq!(tick(0, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(6, Some(Launch::Installer)), Action::Wait);
        assert_eq!(tick(18, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(19, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(60, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(61, Some(Launch::Game)), Action::Started);
        assert_eq!(tick(62, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(63, Some(Launch::Game)), Action::Wait);
        assert_eq!(tick(64, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(65, None), Action::Wait);
        assert_eq!(tick(66, Some(Launch::Other)), Action::Wait);
        assert_eq!(tick(68, Some(Launch::Other)), Action::Finished);
    }

    #[test]
    fn wave5_crash_monitor_requires_positive_process_lifetime_evidence() {
        let mk = |state, birth| format!("27 (game) {state} {}{birth} 0", "0 ".repeat(18));
        assert!(!instance_ended(12, Ok(mk("S", 12))));
        assert!(instance_ended(12, Ok(mk("S", 13))));
        assert!(instance_ended(12, Ok(mk("Z", 12))));
        assert!(instance_ended(12, Err(std::io::ErrorKind::NotFound.into())));
        assert!(!instance_ended(12, Err(std::io::ErrorKind::PermissionDenied.into())));
        assert!(!instance_ended(12, Ok("partial stat".into())));
    }

    #[test]
    fn unreadable_snapshot_cannot_become_an_empty_game_sample() {
        let clear = Some(Launch::Other);
        assert_eq!(merge(clear, Err(std::io::ErrorKind::NotFound.into())), clear);
        let unknown = merge(clear, Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(unknown, None);
        assert_eq!(merge(unknown, Ok(Launch::Other)), None);
        assert_eq!(merge(unknown, Ok(Launch::Installer)), None);
        assert_eq!(merge(unknown, Ok(Launch::Game)), Some(Launch::Game));
        assert_eq!(merge(Some(Launch::Busy), Ok(Launch::Installer)), Some(Launch::Installer));
    }

    #[test]
    fn another_reaper_or_replaced_client_vetoes_global_shutdown() {
        let now = Instant::now();
        let mut w = Watch::default();
        let busy = merge(Some(Launch::Other), Ok(Launch::Busy));
        assert_eq!(w.sample(now, Some(Launch::Game)), Action::Started);
        assert_eq!(w.sample(now, busy), Action::Wait);
        assert_eq!(w.sample(now + Duration::from_secs(2), busy), Action::Finished);
        let owner = Some((12, 345));
        let clear = Some(Launch::Other);
        assert!(!may_close(busy, owner, owner));
        assert!(!may_close(None, owner, owner));
        assert!(!may_close(clear, owner, Some((12, 567))));
        assert!(!may_close(clear, None, owner));
        assert!(!may_close(clear, None, None));
        assert!(may_close(clear, owner, owner));
    }

    #[test]
    fn an_unreaped_client_is_not_alive() {
        let raw = "111 (a ) b) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 345 0";
        assert_eq!(process_start(raw), Some(345));
        assert_eq!(process_start(&raw.replace(") S ", ") Z ")), None);
        assert_eq!(process_start("111 (steam) S 1"), None);
    }

    #[test]
    fn exit_quiet_window_resets_on_installer_or_unreadable_and_vetoes_non_idle_clients() {
        let start = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.sample(start, Some(Launch::Game)), Action::Started);
        assert_eq!(w.sample(start + Duration::from_secs(1), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(2), Some(Launch::Installer)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(3), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(4), None), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(5), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(6), Some(Launch::Other)), Action::Wait);
        assert_eq!(w.sample(start + Duration::from_secs(7), Some(Launch::Other)), Action::Finished);

        let owner = Some((12, 345));
        assert!(!may_close(Some(Launch::Installer), owner, owner));
        assert!(!may_close(Some(Launch::Game), owner, owner));
        assert!(!may_close(Some(Launch::Busy), owner, owner));
        assert!(!may_close(None, owner, owner));
        assert!(!may_close(Some(Launch::Other), owner, None));
        assert!(!may_close(Some(Launch::Other), None, owner));
        assert!(may_close(Some(Launch::Other), owner, owner));
    }
}
