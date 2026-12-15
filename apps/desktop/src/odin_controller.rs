//! Short-lived setup, then one blocking wait for Aurora's exit or a stop signal.
//! This is a separate process launched immediately before the shell execs Aurora.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, process::parent_id};
use std::path::Path;
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};
use tokio::time::{sleep, timeout};
use zbus::{Connection, Proxy};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SERVICE: &str = "org.shadowblip.InputPlumber";
const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
const COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";
const ORIGINAL: [&str; 3] = ["deck-uhid", "keyboard", "mouse"];
const AUGMENTED: [&str; 4] = ["deck-uhid", "keyboard", "mouse", "xb360"];

pub fn run() {
    if std::env::var_os("AURORA_ODIN_SESSION").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    if let Err(e) = guard() {
        eprintln!("aurora-pad: {e}");
    }
}

fn guard() -> Result<()> {
    let pid: u32 = std::env::args_os().nth(2).and_then(|arg| arg.to_str()?.parse().ok()).ok_or("invalid parent PID")?;
    if pid <= 1 || pid != parent_id() {
        return Ok(());
    }
    let watch = Watch::new(pid)?;
    // Allow the shell to exec Aurora and its SDL reader to open the Deck pad.
    let parent = Path::new("/proc").join(pid.to_string());
    if watch.stopped(2000)? || !same_parent(pid, &parent)? || has_pad(&parent)? {
        return Ok(());
    }
    let rt = Builder::new_current_thread().enable_all().build()?;
    let original = rt.block_on(async { timeout(Duration::from_secs(3), Controller::read()).await })??;
    if !original.matches(&ORIGINAL) || !same_parent(pid, &parent)? || has_pad(&parent)? || watch.stopped(0)? {
        return Ok(());
    }
    // Arm cleanup before sending the request. A timeout may still mean the
    // service accepted the change. Only an exact match is eligible for rollback.
    let mut session = Session { rt: &rt, original, activation: Activation::Pending };
    rt.block_on(async { timeout(Duration::from_secs(5), session.original.add_xbox()).await })??;
    if !watch.stopped(1000)? {
        session.activation = rt.block_on(async { timeout(Duration::from_secs(3), session.original.confirm(&watch)).await })??;
        match &session.activation {
            Activation::Pending => return Ok(()),
            Activation::Superseded => return Err("controller changed during setup; leaving targets untouched".into()),
            Activation::Confirmed(_) => {}
        }
        eprintln!("aurora-pad: temporary xb360 target active");
        watch.stopped(-1)?;
    }
    Ok(())
}

pub(crate) fn same_parent(pid: u32, parent: &Path) -> io::Result<bool> {
    let ours = fs::metadata("/proc/self/exe")?;
    let theirs = fs::metadata(parent.join("exe"))?;
    Ok(parent_id() == pid && (ours.dev(), ours.ino()) == (theirs.dev(), theirs.ino()))
}

// Conservative duplicate prevention, matching the previous session helper.
// Only inspect symlink names. Never open the input devices or read events.
fn has_pad(parent: &Path) -> io::Result<bool> {
    for fd in fs::read_dir(parent.join("fd"))? {
        let path = match fs::read_link(fd?.path()) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if ["/dev/input/event", "/dev/input/js", "/dev/hidraw"].iter().any(|prefix| path.as_os_str().as_encoded_bytes().starts_with(prefix.as_bytes())) {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Controller {
    owner: String,
    name: String,
    targets: Vec<String>,
    paths: Vec<String>,
}

impl Controller {
    async fn read() -> Result<Self> {
        // Use a fresh snapshot and pin calls to a unique owner. Never start a
        // stopped service or overwrite a restarted InputPlumber's configuration.
        let bus = Connection::system().await?;
        let dbus = Proxy::new(&bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").await?;
        let owner: String = dbus.call("GetNameOwner", &(SERVICE,)).await?;
        let pad = Proxy::new(&bus, owner.as_str(), DEVICE, COMPOSITE).await?;
        let name: String = pad.get_property("Name").await?;
        let paths: Vec<String> = pad.get_property("TargetDevices").await?;
        drop(pad);
        let mut targets = Vec::new();
        for path in &paths {
            let target = Proxy::new(&bus, owner.as_str(), path.as_str(), "org.shadowblip.Input.Target").await?;
            targets.push(target.get_property::<String>("DeviceType").await?);
        }
        Ok(Self { owner, name, targets, paths })
    }

    fn valid_paths(&self) -> bool {
        self.targets.len() == self.paths.len()
            && self.paths.iter().enumerate().all(|(i, path)| !path.is_empty() && !self.paths[..i].contains(path))
    }

    fn matches(&self, expected: &[&str]) -> bool {
        if !self.valid_paths() {
            return false;
        }
        let mut types: Vec<&str> = self.targets.iter().map(String::as_str).collect();
        types.sort_unstable();
        self.name == "AYN Odin 3" && types.as_slice() == expected
    }

    fn owns(&self, current: &Self) -> bool {
        self.matches(&ORIGINAL) && self.owner == current.owner && current.matches(&AUGMENTED)
    }

    // A new target can have the same type under the same daemon. Match
    // the observed object/type pairs without relying on enumeration order.
    // Both snapshots must already match AUGMENTED.
    fn same_bindings(&self, other: &Self) -> bool {
        self.paths.len() == other.paths.len()
            && self.paths.iter().zip(&self.targets).all(|pair| other.paths.iter().zip(&other.targets).any(|p| p == pair))
    }

    fn settling(&self, current: &Self) -> bool {
        self.owner == current.owner
            && self.name == current.name
            && current.targets.len() < AUGMENTED.len()
            && current.valid_paths()
            && current.targets.iter().enumerate().all(|(i, target)| {
                AUGMENTED.contains(&target.as_str()) && !current.targets[..i].contains(target)
            })
    }

    // Target creation may still be in flight after the first second.
    // Observe only, within the caller's existing timeout. Never add twice.
    async fn confirm(&self, watch: &Watch) -> Result<Activation> {
        for attempt in 0..5 {
            if attempt != 0 {
                sleep(Duration::from_millis(300)).await;
            }
            if watch.stopped(0)? {
                return Ok(Activation::Pending);
            }
            let current = match Self::read().await {
                Err(_) if attempt < 4 => continue,
                other => other?,
            };
            if self.owns(&current) {
                return Ok(Activation::Confirmed(current));
            }
            if !self.settling(&current) {
                return Ok(Activation::Superseded);
            }
        }
        Err("temporary controller targets not confirmed".into())
    }

    async fn set(&self, targets: &[String]) -> Result<()> {
        let bus = Connection::system().await?;
        let pad = Proxy::new(&bus, self.owner.as_str(), DEVICE, COMPOSITE).await?;
        pad.call::<_, _, ()>("SetTargetDevices", &(targets,)).await?;
        Ok(())
    }

    async fn add_xbox(&self) -> Result<()> {
        let mut targets = self.targets.clone();
        targets.push("xb360".into());
        self.set(&targets).await
    }
}

enum Activation {
    Pending,
    Confirmed(Controller),
    // Never reclaim a target after an unrelated configuration appeared.
    Superseded,
}

struct Session<'a> {
    rt: &'a Runtime,
    original: Controller,
    activation: Activation,
}

impl Session<'_> {
    async fn restore(&self) -> Result<()> {
        // Allow late creation after a quick exit. Reserve separate readback
        // attempts even if the last observation is the first complete set.
        // The outer five-second deadline still bounds all D-Bus operations.
        let confirmed = match &self.activation {
            Activation::Pending => None,
            Activation::Confirmed(active) => Some(active),
            Activation::Superseded => return Ok(()),
        };
        let mut observed = None;
        let mut requested = false;
        let mut attempts = 0;
        let mut remaining = 9;
        let mut first = true;
        while remaining != 0 {
            remaining -= 1;
            if !first {
                sleep(Duration::from_millis(300)).await;
            }
            first = false;
            let current = match Controller::read().await {
                Err(_) if remaining != 0 => continue,
                other => other?,
            };
            if self.original.owner != current.owner || current.name != self.original.name {
                return Ok(());
            }
            if current.matches(&ORIGINAL) && (requested || confirmed.is_some() || observed.is_some()) {
                eprintln!("aurora-pad: original controller targets restored");
                return Ok(());
            }
            if !self.original.owns(&current) {
                if self.original.settling(&current) {
                    continue;
                }
                return Ok(());
            }
            if requested {
                continue;
            }
            if let Some(active) = confirmed.or(observed.as_ref()) {
                if !active.same_bindings(&current) {
                    return Err("controller target identity changed; skipping restore".into());
                }
            } else {
                // An unacknowledged setup may only become visible on exit.
                // Pin that snapshot too, before retrying a lost reply.
                observed = Some(current);
            }
            attempts += 1;
            match self.original.set(&self.original.targets).await {
                Err(_) if attempts < 4 && remaining != 0 => continue,
                other => other?,
            }
            requested = true;
            remaining = 4;
        }
        if requested {
            Err("restored targets not confirmed".into())
        } else {
            Err("temporary controller targets not observed; no restore attempted".into())
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        match self.rt.block_on(async { timeout(Duration::from_secs(5), self.restore()).await }) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("aurora-pad: restore failed: {e}"),
            Err(_) => eprintln!("aurora-pad: restore timed out"),
        }
    }
}

struct Watch {
    parent: OwnedFd,
    signals: OwnedFd,
}

impl Watch {
    fn new(pid: u32) -> io::Result<Self> {
        // SAFETY: run before starting any threads in this dedicated process.
        // The initialized mask stays blocked until exit, including during
        // rollback, so signal handlers never need to perform D-Bus work.
        unsafe {
            libc::prctl(libc::PR_SET_NAME, c"aurora-pad".as_ptr(), 0, 0, 0);
            let mut mask = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut mask);
            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&mut mask, sig);
            }
            if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let signals = OwnedFd::from_raw_fd(fd);
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as libc::c_int;
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { parent: OwnedFd::from_raw_fd(fd), signals })
        }
    }

    fn stopped(&self, timeout_ms: i32) -> io::Result<bool> {
        let mut fds = [&self.parent, &self.signals].map(|fd| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        // SAFETY: both file descriptors and the writable array live through poll.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if ready < 0 { Err(io::Error::last_os_error()) } else { Ok(ready != 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixStream};

    fn odin(types: &[&str]) -> Controller {
        Controller {
            owner: ":1.10".into(),
            name: "AYN Odin 3".into(),
            targets: types.iter().map(|s| s.to_string()).collect(),
            paths: types.iter().map(|s| format!("/mock/{s}")).collect(),
        }
    }

    #[test]
    fn only_manage_the_expected_controller_and_exact_target_sets() {
        let original = odin(&["mouse", "deck-uhid", "keyboard"]);
        assert!(original.matches(&ORIGINAL));
        assert!(!odin(&["mouse", "mouse", "keyboard"]).matches(&ORIGINAL));
        let mut current = odin(&["xb360", "mouse", "keyboard", "deck-uhid"]);
        assert!(!current.matches(&ORIGINAL));
        assert!(original.owns(&current));
        current.owner = ":1.11".into();
        assert!(!original.owns(&current));
        current.owner.clone_from(&original.owner);
        current.name = "Other controller".into();
        assert!(!original.owns(&current));
        assert!(!original.owns(&odin(&["xb360", "keyboard", "mouse"])));
        assert!(!original.owns(&odin(&["xb360", "deck-uhid", "keyboard", "mouse", "ds5"])));
    }

    #[test]
    fn a_replacement_with_the_same_type_is_not_our_confirmed_target() {
        let original = odin(&ORIGINAL);
        let active = odin(&AUGMENTED);
        let mut current = odin(&["mouse", "keyboard", "deck-uhid", "xb360"]);
        assert!(active.same_bindings(&current));
        current.paths.swap(0, 1);
        assert!(!active.same_bindings(&current));
        current.paths.swap(0, 1);
        current.paths[3] = "/mock/replacement".into();
        assert!(original.owns(&current));
        assert!(!active.same_bindings(&current));
    }

    #[test]
    fn pending_activation_accepts_only_partial_snapshots_of_the_same_device() {
        let original = odin(&ORIGINAL);
        assert!(original.settling(&odin(&ORIGINAL)));
        assert!(original.settling(&odin(&["keyboard", "xb360"])));
        assert!(!original.settling(&odin(&["keyboard", "keyboard"])));
        assert!(!original.settling(&odin(&["ds5"])));
        let mut other = odin(&ORIGINAL);
        other.owner = ":1.20".into();
        assert!(!original.settling(&other));
    }

    #[test]
    fn ambiguous_target_paths_do_not_authorize_a_write() {
        let mut original = odin(&ORIGINAL);
        original.paths[1] = original.paths[0].clone();
        assert!(!original.matches(&ORIGINAL));
        let mut current = odin(&AUGMENTED);
        current.paths.pop();
        assert!(!odin(&ORIGINAL).owns(&current));
        let mut partial = odin(&["keyboard", "xb360"]);
        partial.paths[1] = partial.paths[0].clone();
        assert!(!odin(&ORIGINAL).settling(&partial));
        partial.paths.pop();
        assert!(!odin(&ORIGINAL).settling(&partial));
    }

    #[test]
    fn open_input_descriptor_prevents_a_duplicate_without_reading_events() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-pad-{}-{nonce}", std::process::id()));
        fs::create_dir_all(root.join("fd")).unwrap();
        symlink("/dev/null", root.join("fd/0")).unwrap();
        assert!(!has_pad(&root).unwrap());
        for path in ["/dev/input/event17", "/dev/input/js0", "/dev/hidraw2"] {
            symlink(path, root.join("fd/1")).unwrap();
            assert!(has_pad(&root).unwrap());
            fs::remove_file(root.join("fd/1")).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn either_exit_or_signal_wakes_the_guard() {
        for exit in [true, false] {
            let (a, parent) = UnixStream::pair().unwrap();
            let (b, signal) = UnixStream::pair().unwrap();
            let watch = Watch { parent: a.into(), signals: b.into() };
            assert!(!watch.stopped(0).unwrap());
            if exit { drop(parent) } else { drop(signal) }
            assert!(watch.stopped(200).unwrap());
        }
    }
}
