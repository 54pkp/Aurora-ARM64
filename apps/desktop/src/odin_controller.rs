//! Short-lived setup, then one blocking wait for Aurora's exit or a stop signal.
//! This is a separate process launched immediately before the shell execs Aurora.

use futures_util::{
    Stream, StreamExt,
    future::{try_join, try_join_all},
};
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, process::parent_id};
use std::path::Path;
use std::time::Duration;
use tokio::io::{Interest, unix::AsyncFd};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use zbus::{Connection, Proxy, proxy::MethodFlags, zvariant::OwnedValue};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SERVICE: &str = "org.shadowblip.InputPlumber";
const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
const COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";
const TARGET: &str = "org.shadowblip.Input.Target";
const LOGIN_BUS: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const LOGIN_MANAGER: &str = "org.freedesktop.login1.Manager";
const ORIGINAL: [&str; 3] = ["deck-uhid", "keyboard", "mouse"];
const AUGMENTED: [&str; 4] = ["deck-uhid", "keyboard", "mouse", "xb360"];
const DS5_BASE: [&str; 3] = ["ds5", "keyboard", "mouse"];
const DS5_WITH_COMPANION: [&str; 4] = ["ds5", "keyboard", "mouse", "xb360"];
/// Short bounded backoff when waiting for the parent shell to finish `exec`ing Aurora.
const PARENT_READY_BACKOFF_MS: &[i32] = &[25, 50, 50, 100, 150, 200, 200, 200];
/// Short bounded backoff when InputPlumber is still registering on D-Bus at boot.
const READ_READY_BACKOFF_MS: &[u64] = &[50, 100, 150, 200];
/// One immediate probe plus five retries after a verified restart, at most 10.2 s
/// of requested waits/read deadlines in total. Never extend the 30 s health poll.
const RESTART_READY_BACKOFF_MS: &[u64] = &[100, 200, 400, 800, 1200];
const RESTART_READ_TIMEOUT: Duration = Duration::from_millis(1250);
const SLEEP_SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(3);
const SLEEP_SUBSCRIBE_RETRY_MIN: Duration = Duration::from_secs(1);
const SLEEP_SUBSCRIBE_RETRY_MAX: Duration = Duration::from_secs(15);
/// Immediate t=0 confirmation check followed by short bounded backoff while targets settle.
const CONFIRM_BACKOFF_MS: &[u64] = &[0, 50, 100, 150, 250, 250, 250, 250, 250, 250];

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
    // Wait with short bounded backoff only if the parent shell hasn't finished
    // exec'ing Aurora yet; return immediately when ready or if a pad is already open.
    let parent = Path::new("/proc").join(pid.to_string());
    if !wait_for_parent_ready(
        PARENT_READY_BACKOFF_MS,
        |ms| watch.stopped(ms),
        || same_parent(pid, &parent),
    )? || has_pad(&parent)?
    {
        return Ok(());
    }
    let rt = Builder::new_current_thread().enable_all().build()?;
    let Some(original) = rt
        .block_on(async {
            timeout(
                Duration::from_secs(3),
                Controller::read_when_ready(READ_READY_BACKOFF_MS, || watch.stopped(0), Controller::read),
            )
            .await
        })
        .map_err(|_| "controller snapshot timed out")??
    else {
        return Ok(());
    };
    if original.companion_targets().is_none() || !same_parent(pid, &parent)? || has_pad(&parent)? || watch.stopped(0)? {
        return Ok(());
    }
    // Arm cleanup before sending the request. A timeout may still mean the
    // service accepted the change. Only an exact match is eligible for rollback.
    let mut session = Session { rt: &rt, original, activation: Activation::Pending };
    rt.block_on(async { timeout(Duration::from_secs(5), session.original.add_xbox()).await })
        .map_err(|_| "temporary controller request timed out")??;
    if !watch.stopped(0)? {
        session.activation = rt.block_on(async { timeout(Duration::from_secs(3), session.original.confirm(&watch)).await })
            .map_err(|_| "temporary controller confirmation timed out")??;
        match &session.activation {
            Activation::Pending | Activation::Observed(_) => return Ok(()),
            Activation::Superseded => return Err("controller changed during setup; leaving targets untouched".into()),
            Activation::Confirmed(_) => {}
        }
        eprintln!("aurora-pad: temporary xb360 target active");
        if let Err(e) = rt.block_on(watch_and_reconcile(&watch, &mut session)) {
            eprintln!("aurora-pad: wake/restart watcher exited ({e}); falling back to blocking wait");
            watch.stopped(-1)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReconcilePlan {
    ReapplyXb360,
    RefreshOwner,
    NoOp,
}

fn plan_wake_or_restart_reconcile(
    original: &Controller,
    confirmed: &Controller,
    current: &Controller,
) -> ReconcilePlan {
    let Some((base, augmented)) = original.companion_targets() else { return ReconcilePlan::NoOp; };
    if current.owner == confirmed.owner {
        if dropped_owned_companion(confirmed, current) { ReconcilePlan::ReapplyXb360 } else { ReconcilePlan::NoOp }
    } else if current.matches(base) {
        ReconcilePlan::ReapplyXb360
    } else if current.matches(augmented) {
        ReconcilePlan::RefreshOwner
    } else {
        ReconcilePlan::NoOp
    }
}

// A periodic check is allowed to repair only the original three *confirmed* object/type
// bindings under the same daemon. Explicit switches or replacements remain untouched.
fn dropped_owned_companion(confirmed: &Controller, current: &Controller) -> bool {
    current.owner == confirmed.owner && current.owns(confirmed)
        && current.paths.iter().zip(&current.targets).all(|p| confirmed.paths.iter().zip(&confirmed.targets).any(|c| c == p))
}

async fn reconcile_after_event(
    bus: &Connection,
    watch: &Watch,
    session: &mut Session<'_>,
    reason: &str,
) {
    if !matches!(&session.activation, Activation::Confirmed(_) | Activation::Observed(_)) {
        return;
    }
    let Ok(Some(current)) = timeout(Duration::from_secs(3), async {
        if reason == "companion check" {
            // Keep periodic reads unchanged: they are not proof of a restart.
            return Controller::read_when_ready(
                READ_READY_BACKOFF_MS, || watch.stopped(0), Controller::read,
            ).await.ok().flatten();
        }
        let expected = session.original.companion_targets()?;
        // A wake can arrive before all targets register. Use the same readiness
        // criteria as restart, but a shorter budget and pin the first observed owner.
        let observation = read_settled_targets_with(
            None, expected, READ_READY_BACKOFF_MS, RESTART_READ_TIMEOUT, || async {
                if watch.stopped(0)? {
                    return Ok(None);
                }
                Controller::read_on(bus, None).await
            },
        ).await?;
        Some(match observation {
            RestartObservation::Ready(current) | RestartObservation::Conflict(current) => current,
        })
    }).await else {
        return;
    };
    reconcile_snapshot(watch, session, reason, current).await;
}

async fn reconcile_snapshot(
    watch: &Watch,
    session: &mut Session<'_>,
    reason: &str,
    current: Controller,
) {
    if watch.stopped(0).unwrap_or(true) { return; }
    let confirmed = match &session.activation {
        Activation::Confirmed(active) | Activation::Observed(active) => active,
        _ => return,
    };
    // A background poll is not permission to adopt a different daemon.
    if reason == "companion check" && current.owner != confirmed.owner { return; }
    match plan_wake_or_restart_reconcile(&session.original, confirmed, &current) {
        ReconcilePlan::ReapplyXb360 => {
            if let Ok(Ok(())) = timeout(Duration::from_secs(5), current.add_xbox()).await {
                if let Ok(Ok(confirmation)) =
                    timeout(Duration::from_secs(3), current.confirm(watch)).await
                    && apply_reapply_confirmation(
                        &mut session.original, &mut session.activation, current, confirmation,
                    )
                {
                    eprintln!("aurora-pad: re-applied xb360 target after {reason}");
                }
            }
        }
        ReconcilePlan::RefreshOwner => {
            eprintln!("aurora-pad: refreshed InputPlumber owner after {reason}");
            session.original.owner = current.owner.clone();
            // This daemon already had a healthy companion. Observe it for future
            // drops but never claim ownership of it or undo it when Aurora exits.
            session.activation = Activation::Observed(current);
        }
        ReconcilePlan::NoOp => {
            // Do not acquire or release the menu worker's InterceptMode here:
            // we own a companion target, not the capture lease. Once a complete
            // external switch is observed, do not reclaim even if its paths
            // later get reused by another Deck/DS5/xb360 target.
            session.retire_if_superseded(&current);
        }
    }
}

// Only a verified confirmation takes new ownership. A complete conflicting
// snapshot retires the session, including its eventual exit-time restoration.
fn apply_reapply_confirmation(
    original: &mut Controller,
    activation: &mut Activation,
    current: Controller,
    confirmation: Activation,
) -> bool {
    match confirmation {
        Activation::Confirmed(confirmed) => {
            *original = current;
            *activation = Activation::Confirmed(confirmed);
            true
        }
        Activation::Superseded => {
            *activation = Activation::Superseded;
            false
        }
        Activation::Pending | Activation::Observed(_) => false,
    }
}

enum RestartObservation {
    Ready(Controller),
    Conflict(Controller),
}

type RestartProbe<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<RestartObservation>> + 'a>>;
type TargetSets = (&'static [&'static str], &'static [&'static str]);

async fn probe_restart(
    bus: &Connection,
    owner: String,
    expected: TargetSets,
) -> Option<RestartObservation> {
    let owner = owner.as_str();
    // Use the same bus connection that delivered the signal and never follow
    // the well-known name to a different owner during a pending retry.
    read_restarted_with(owner, expected, RESTART_READY_BACKOFF_MS, RESTART_READ_TIMEOUT, || {
        Controller::read_on(bus, Some(owner))
    }).await
}

async fn read_restarted_with<R, Fut>(
    owner: &str,
    expected: TargetSets,
    backoff_ms: &[u64],
    read_deadline: Duration,
    read: R,
) -> Option<RestartObservation>
where
    R: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<Controller>>>,
{
    read_settled_targets_with(Some(owner), expected, backoff_ms, read_deadline, read).await
}

async fn read_settled_targets_with<R, Fut>(
    owner: Option<&str>,
    (base, augmented): TargetSets,
    backoff_ms: &[u64],
    read_deadline: Duration,
    mut read: R,
) -> Option<RestartObservation>
where
    R: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<Controller>>>,
{
    let mut owner = owner.map(str::to_owned);
    for &delay_ms in std::iter::once(&0u64).chain(backoff_ms) {
        if delay_ms != 0 {
            sleep(Duration::from_millis(delay_ms)).await;
        }
        let current = match timeout(read_deadline, read()).await {
            Ok(Ok(Some(current))) if owner.as_ref().is_none_or(|owner| *owner == current.owner) => {
                owner.get_or_insert_with(|| current.owner.clone());
                current
            }
            // The name moved again. Only a subsequent verified signal can
            // open a fresh retry window; this one must not follow it.
            Ok(Ok(_)) => return None,
            _ => continue,
        };
        if current.matches(base) || current.matches(augmented) {
            return Some(RestartObservation::Ready(current));
        }
        // Retry only an unambiguous, incomplete subset of the original face
        // plus companion. A complete explicit switch (or malformed inventory)
        // ends this window without enabling a write.
        if current.name != "AYN Odin 3" || !current.partial_targets(augmented) {
            return Some(RestartObservation::Conflict(current));
        }
    }
    None
}

// Retry logind independently: losing PrepareForSleep must not disable the
// InputPlumber owner stream or reset the periodic health timer.
struct SleepSubscription<S> {
    stream: Option<S>,
    retry_at: Instant,
    backoff: Duration,
}

impl<S: Stream + Unpin> SleepSubscription<S> {
    fn new() -> Self {
        Self { stream: None, retry_at: Instant::now(), backoff: SLEEP_SUBSCRIBE_RETRY_MIN }
    }

    fn retry(&mut self) {
        self.retry_at = Instant::now() + self.backoff;
        self.backoff = (self.backoff * 2).min(SLEEP_SUBSCRIBE_RETRY_MAX);
    }

    async fn next<F, Fut>(&mut self, subscribe: F) -> Option<S::Item>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Option<S>>,
    {
        if let Some(stream) = &mut self.stream {
            if let Some(event) = stream.next().await {
                self.backoff = SLEEP_SUBSCRIBE_RETRY_MIN;
                return Some(event);
            }
            self.stream = None;
            self.retry();
        } else {
            sleep_until(self.retry_at).await;
            match timeout(SLEEP_SUBSCRIBE_TIMEOUT, subscribe()).await {
                Ok(Some(stream)) => self.stream = Some(stream),
                _ => self.retry(),
            }
        }
        None
    }
}

/// Multiplex parent-exit `pidfd` + signal `signalfd` with system D-Bus
/// `PrepareForSleep(false)` and `NameOwnerChanged(org.shadowblip.InputPlumber)`
/// so waking from `s2idle` or restarting `inputplumber.service` immediately
/// re-applies only the owned `xb360` companion; only the menu lease may release its intercept.
async fn watch_and_reconcile(watch: &Watch, session: &mut Session<'_>) -> Result<()> {
    // SAFETY: `watch.parent` and `watch.signals` are valid open `OwnedFd`s borrowed for
    // the entire lifetime of `parent_fd` and `signal_fd`.
    let parent_fd =
        unsafe { AsyncFd::register_with_interest(watch.parent.as_fd(), Interest::READABLE) }
            .map_err(|e| e.into_parts().1)?;
    let signal_fd =
        unsafe { AsyncFd::register_with_interest(watch.signals.as_fd(), Interest::READABLE) }
            .map_err(|e| e.into_parts().1)?;
    let mut backoff = Duration::from_secs(1);

    loop {
        if watch.stopped(0)? {
            return Ok(());
        }
        let bus = match timeout(Duration::from_secs(3), Connection::system()).await {
            Ok(Ok(b)) => b,
            _ => {
                tokio::select! {
                    biased;
                    _ = parent_fd.readable() => return Ok(()),
                    _ = signal_fd.readable() => return Ok(()),
                    _ = sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };
        let Ok(dbus) =
            Proxy::new(&bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")
                .await
        else {
            tokio::select! {
                biased;
                _ = parent_fd.readable() => return Ok(()),
                _ = signal_fd.readable() => return Ok(()),
                _ = sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(15));
            continue;
        };
        let Ok(mut owner_changes) = dbus
            .receive_signal_with_args("NameOwnerChanged", &[(0, SERVICE)])
            .await
        else {
            tokio::select! {
                biased;
                _ = parent_fd.readable() => return Ok(()),
                _ = signal_fd.readable() => return Ok(()),
                _ = sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(15));
            continue;
        };
        let mut sleep_signals = SleepSubscription::new();
        backoff = Duration::from_secs(1);
        let period = Duration::from_secs(30);
        let mut health = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut restart: Option<RestartProbe<'_>> = None;

        loop {
            let restart_pending = restart.is_some();
            tokio::select! {
                biased;
                _ = parent_fd.readable() => return Ok(()),
                _ = signal_fd.readable() => return Ok(()),
                change = owner_changes.next() => {
                    let Some(sig) = change else {
                        break;
                    };
                    let body = sig.body();
                    if let Ok((name, old_owner, new_owner)) =
                        body.deserialize::<(String, String, String)>()
                        && name == SERVICE
                        && old_owner != new_owner
                    {
                        // The biased owner branch also cancels a ready-but-not-yet
                        // consumed old result. A loss signal alone grants nothing.
                        restart = None;
                        if new_owner.strip_prefix(':').is_some_and(|id| !id.is_empty())
                            && matches!(&session.activation, Activation::Confirmed(_) | Activation::Observed(_))
                            && let Some(expected) = session.original.companion_targets()
                        {
                            restart = Some(Box::pin(probe_restart(&bus, new_owner, expected)));
                        }
                    }
                }
                sleep_ev = sleep_signals.next(|| async {
                    let login = Proxy::new(&bus, LOGIN_BUS, LOGIN_PATH, LOGIN_MANAGER).await.ok()?;
                    login.receive_signal("PrepareForSleep").await.ok()
                }) => {
                    let Some(sig) = sleep_ev else { continue; };
                    match sig.body().deserialize::<bool>() {
                        Ok(true) => restart = None,
                        // Don't race a verified restart with an unpinned wake read.
                        Ok(false) if !restart_pending => {
                            reconcile_after_event(&bus, watch, session, "PrepareForSleep(false)").await;
                        }
                        _ => {}
                    }
                }
                observation = async {
                    match restart.as_mut() {
                        Some(probe) => probe.as_mut().await,
                        None => std::future::pending().await,
                    }
                }, if restart_pending => {
                    restart = None;
                    if watch.stopped(0)? { return Ok(()); }
                    match observation {
                        Some(RestartObservation::Ready(current)) => {
                            reconcile_snapshot(watch, session, "InputPlumber restart", current).await;
                        }
                        Some(RestartObservation::Conflict(current)) => {
                            session.retire_if_superseded(&current);
                        }
                        None => {}
                    }
                }
                _ = health.tick(), if !restart_pending => {
                    reconcile_after_event(&bus, watch, session, "companion check").await;
                }
            }
        }
    }
}

/// Poll for the parent shell to finish `exec`ing Aurora without an unconditional sleep.
/// Returns `Ok(true)` immediately once `is_ready()` succeeds, or `Ok(false)` on stop/timeout.
fn wait_for_parent_ready(
    backoff_ms: &[i32],
    mut stopped: impl FnMut(i32) -> io::Result<bool>,
    mut is_ready: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    if stopped(0)? {
        return Ok(false);
    }
    if is_ready()? {
        return Ok(true);
    }
    for &delay_ms in backoff_ms {
        if stopped(delay_ms)? {
            return Ok(false);
        }
        if is_ready()? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn same_parent(pid: u32, parent: &Path) -> io::Result<bool> {
    let ours = fs::metadata("/proc/self/exe")?;
    let theirs = fs::metadata(parent.join("exe"))?;
    Ok(parent_id() == pid && (ours.dev(), ours.ino()) == (theirs.dev(), theirs.ino()))
}

// A Deck HID interface can be open for motion without SDL exposing a usable
// standard gamepad. Check only descriptor names and kernel capability metadata;
// never open the input device, read events or change hidraw permissions.
fn descriptor_is_standard_pad(path: &Path, sys_input: &Path) -> bool {
    if path.parent() != Some(Path::new("/dev/input")) { return false; }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let numbered = |prefix: &str| name.strip_prefix(prefix)
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()));
    if numbered("js") { return true; }
    if !numbered("event") { return false; }
    // BTN_GAMEPAD..BTN_THUMBR live together in the same kernel bitmap word.
    // Odin's arm64 kernel exports unsigned-long chunks most-significant first.
    let keys = sys_input.join(name).join("device/capabilities/key");
    match fs::read_to_string(keys) {
        Ok(bits) => {
            const GAMEPAD: usize = 0x130;
            let word = bits.split_whitespace().rev().nth(GAMEPAD / usize::BITS as usize);
            word.and_then(|s| usize::from_str_radix(s, 16).ok()).is_some_and(|v|
                ((v >> (GAMEPAD % usize::BITS as usize)) & 0x7fff) != 0)
        }
        // If kernel metadata is not readable, preserve the existing device
        // rather than risk adding a duplicate endpoint.
        Err(_) => true,
    }
}
fn has_pad(parent: &Path) -> io::Result<bool> {
    for fd in fs::read_dir(parent.join("fd"))? {
        let path = match fs::read_link(fd?.path()) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if descriptor_is_standard_pad(&path, Path::new("/sys/class/input")) {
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
        let bus = Connection::system().await?;
        Self::read_on(&bus, None).await?.ok_or_else(|| "missing controller snapshot".into())
    }

    async fn read_on(bus: &Connection, expected_owner: Option<&str>) -> Result<Option<Self>> {
        // Pin calls to a unique owner. Never start a stopped service or
        // follow a replacement owner under an earlier restart signal.
        let dbus = Proxy::new(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").await?;
        let owner = dbus.call_with_flags::<_, _, String>(
            "GetNameOwner", MethodFlags::NoAutoStart.into(), &(SERVICE,),
        ).await?.ok_or("missing InputPlumber owner reply")?;
        if expected_owner.is_some_and(|expected| expected != owner.as_str()) {
            return Ok(None);
        }
        // zbus defaults to a lazy property cache. Its first get_property()
        // subscribes to changes and reads GetAll, including unrelated values.
        // Ask the pinned owner for the named property only. No subscriptions.
        let sample = Self::snapshot(&owner, async |path, interface, key| {
            let proxy = Proxy::new(bus, owner.as_str(), path, "org.freedesktop.DBus.Properties").await?;
            Ok(proxy.call_with_flags::<_, _, OwnedValue>(
                "Get", MethodFlags::NoAutoStart.into(), &(interface, key),
            ).await?.ok_or("missing controller property reply")?)
        }).await?;
        let end = dbus.call_with_flags::<_, _, String>(
            "GetNameOwner", MethodFlags::NoAutoStart.into(), &(SERVICE,),
        ).await?.ok_or("missing InputPlumber owner readback")?;
        if end != owner {
            return if expected_owner.is_some() {
                Ok(None)
            } else {
                Err("InputPlumber changed while reading controller targets".into())
            };
        }
        Ok(Some(sample))
    }

    async fn snapshot(owner: &str, get: impl AsyncFn(&str, &str, &str) -> Result<OwnedValue>) -> Result<Self> {
        if !owner.starts_with(':') {
            return Err("expected a unique InputPlumber owner".into());
        }
        let (name, paths) = try_join(
            get(DEVICE, COMPOSITE, "Name"), get(DEVICE, COMPOSITE, "TargetDevices"),
        ).await?;
        let name = String::try_from(name)?;
        let paths = Vec::<String>::try_from(paths)?;
        let mut current = Self { owner: owner.into(), name, paths, targets: Vec::new() };
        // A foreign or ambiguous set must supersede setup, not turn into a
        // transient read error and get retried over a changed configuration.
        if current.name != "AYN Odin 3" || current.paths.len() > AUGMENTED.len() || !current.distinct_paths() {
            return Ok(current);
        }
        // try_join_all preserves path order even if replies arrive out of order.
        let types = try_join_all(current.paths.iter().map(|path| get(path, TARGET, "DeviceType"))).await?;
        current.targets = types.into_iter().map(String::try_from).collect::<std::result::Result<_, _>>()?;
        Ok(current)
    }

    fn distinct_paths(&self) -> bool {
        self.paths.iter().enumerate().all(|(i, path)| !path.is_empty() && !self.paths[..i].contains(path))
    }

    fn valid_paths(&self) -> bool {
        self.targets.len() == self.paths.len() && self.distinct_paths()
    }

    fn matches(&self, expected: &[&str]) -> bool {
        if !self.valid_paths() {
            return false;
        }
        let mut types: Vec<&str> = self.targets.iter().map(String::as_str).collect();
        types.sort_unstable();
        self.name == "AYN Odin 3" && types.as_slice() == expected
    }

    // Pin the primary face selected at entry. Never rewrite a deliberate
    // Deck <-> DS5 switch, an Xbox-only profile, or a mixed/foreign profile.
    fn companion_targets(&self) -> Option<TargetSets> {
        if self.matches(&ORIGINAL) { Some((&ORIGINAL, &AUGMENTED)) }
        else if self.matches(&DS5_BASE) { Some((&DS5_BASE, &DS5_WITH_COMPANION)) }
        else { None }
    }

    fn owns(&self, current: &Self) -> bool {
        self.owner == current.owner && self.companion_targets().is_some_and(|(_, augmented)| current.matches(augmented))
    }

    // A new target can have the same type under the same daemon. Match
    // the observed object/type pairs without relying on enumeration order.
    // Both snapshots must already match AUGMENTED.
    fn same_bindings(&self, other: &Self) -> bool {
        self.paths.len() == other.paths.len()
            && self.paths.iter().zip(&self.targets).all(|pair| other.paths.iter().zip(&other.targets).any(|p| p == pair))
    }

    fn same_snapshot(&self, other: &Self) -> bool {
        self.owner == other.owner && self.name == other.name
            && self.valid_paths() && other.valid_paths() && self.same_bindings(other)
    }

    fn superseded_by(&self, confirmed: &Self, current: &Self) -> bool {
        // A partial inventory after suspend is not evidence of an explicit switch.
        if current.name != self.name { return true; }
        if !current.valid_paths() || current.targets.len() < ORIGINAL.len()
            || confirmed.same_snapshot(current) { return false; }
        if confirmed.owner == current.owner && current.paths.len() < confirmed.paths.len()
            && current.paths.iter().zip(&current.targets).all(|p| confirmed.paths.iter().zip(&confirmed.targets).any(|c| c == p)) {
            return false; // One of the unchanged auxiliaries can still be enumerating.
        }
        !dropped_owned_companion(confirmed, current)
    }

    fn settling(&self, current: &Self) -> bool {
        let Some((_, augmented)) = self.companion_targets() else { return false; };
        self.owner == current.owner && self.name == current.name && current.partial_targets(augmented)
    }

    fn partial_targets(&self, expected: &[&str]) -> bool {
        self.targets.len() < expected.len()
            && self.valid_paths()
            && self.targets.iter().enumerate().all(|(i, target)| {
                expected.contains(&target.as_str()) && !self.targets[..i].contains(target)
            })
    }

    // Retry transient D-Bus startup failures with short bounded backoff,
    // returning immediately on first success or stop signal.
    async fn read_when_ready<S, R, Fut>(
        backoff_ms: &[u64],
        mut stopped: S,
        mut read: R,
    ) -> Result<Option<Self>>
    where
        S: FnMut() -> io::Result<bool>,
        R: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Self>>,
    {
        let mut last_err = None;
        for (attempt, &delay_ms) in std::iter::once(&0u64).chain(backoff_ms.iter()).enumerate() {
            if delay_ms != 0 {
                sleep(Duration::from_millis(delay_ms)).await;
            }
            if stopped()? {
                return Ok(None);
            }
            match read().await {
                Ok(controller) => return Ok(Some(controller)),
                Err(e) => {
                    last_err = Some(e);
                    if attempt == backoff_ms.len() {
                        break;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "controller snapshot failed".into()))
    }

    // Target creation may still be in flight right after `add_xbox()`.
    // Probe immediately at t=0, then back off within the caller's existing timeout. Never add twice.
    async fn confirm(&self, watch: &Watch) -> Result<Activation> {
        self.confirm_with(CONFIRM_BACKOFF_MS, || watch.stopped(0), Self::read).await
    }

    async fn confirm_with<S, R, Fut>(
        &self,
        backoff_ms: &[u64],
        mut stopped: S,
        mut read: R,
    ) -> Result<Activation>
    where
        S: FnMut() -> io::Result<bool>,
        R: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Self>>,
    {
        let last = backoff_ms.len().saturating_sub(1);
        for (attempt, &delay_ms) in backoff_ms.iter().enumerate() {
            if delay_ms != 0 {
                sleep(Duration::from_millis(delay_ms)).await;
            }
            if stopped()? {
                return Ok(Activation::Pending);
            }
            let current = match read().await {
                Err(_) if attempt < last => continue,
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
        // A trial, hotplug or restart may have replaced the sampled target
        // while the caller awaited D-Bus. Never apply or restore against it.
        if !self.same_snapshot(&Self::read().await?) {
            return Err("controller inventory changed before target write".into());
        }
        let bus = Connection::system().await?;
        let pad = Proxy::new(&bus, self.owner.as_str(), DEVICE, COMPOSITE).await?;
        pad.call_with_flags::<_, _, ()>(
            "SetTargetDevices", MethodFlags::NoAutoStart.into(), &(targets,),
        ).await?.ok_or("missing controller change reply")?;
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
    Observed(Controller),
    // Never reclaim a target after an unrelated configuration appeared.
    Superseded,
}

struct Session<'a> {
    rt: &'a Runtime,
    original: Controller,
    activation: Activation,
}

impl Session<'_> {
    fn retire_if_superseded(&mut self, current: &Controller) {
        if let Activation::Confirmed(confirmed) | Activation::Observed(confirmed) = &self.activation
            && self.original.superseded_by(confirmed, current)
        {
            self.activation = Activation::Superseded;
        }
    }

    async fn restore(&self) -> Result<()> {
        // Allow late creation after a quick exit. Reserve separate readback
        // attempts even if the last observation is the first complete set.
        // The outer five-second deadline still bounds all D-Bus operations.
        let confirmed = match &self.activation {
            Activation::Pending => None,
            Activation::Confirmed(active) => Some(active),
            Activation::Superseded | Activation::Observed(_) => return Ok(()),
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
            if self.original.companion_targets().is_some_and(|(base, _)| current.matches(base)) && (requested || confirmed.is_some() || observed.is_some()) {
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
            let active = confirmed.or(observed.as_ref()).ok_or("missing confirmed target bindings")?;
            match active.set(&self.original.targets).await {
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
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let signals = OwnedFd::from_raw_fd(fd);
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as libc::c_int;
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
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
    fn only_requested_properties_are_read_and_types_keep_their_paths() {
        use zbus::zvariant::Value;
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let calls = std::cell::Cell::new(0);
        let get = async |path: &str, interface: &str, key: &str| -> Result<OwnedValue> {
            calls.set(calls.get() + 1);
            let value = match (path, interface, key) {
                (DEVICE, COMPOSITE, "Name") => Value::from("AYN Odin 3"),
                (DEVICE, COMPOSITE, "TargetDevices") => Value::from(vec!["/a", "/b", "/c"]),
                ("/a", TARGET, "DeviceType") => {
                    tokio::task::yield_now().await;
                    Value::from("mouse")
                }
                ("/b", TARGET, "DeviceType") => Value::from("deck-uhid"),
                ("/c", TARGET, "DeviceType") => Value::from("keyboard"),
                _ => panic!("unexpected controller query"),
            };
            Ok(OwnedValue::try_from(value)?)
        };
        assert!(rt.block_on(Controller::snapshot(SERVICE, &get)).is_err());
        assert_eq!(calls.get(), 0);
        let pad = rt.block_on(Controller::snapshot(":1.10", &get)).unwrap();
        assert_eq!(calls.get(), 5);
        assert!(pad.matches(&ORIGINAL));
        assert_eq!(pad.targets, ["mouse", "deck-uhid", "keyboard"]);
        assert_eq!(pad.paths, ["/a", "/b", "/c"]);
    }

    #[test]
    fn duplicate_or_excess_targets_are_not_queried_or_retried_as_partial() {
        use zbus::zvariant::Value;
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let original = odin(&ORIGINAL);
        for paths in [vec!["/a", "/a"], vec!["/a", "/b", "/c", "/d", "/e"]] {
            let pad = rt.block_on(Controller::snapshot(":1.10", async |path, interface, key| {
                let value = match (path, interface, key) {
                    (DEVICE, COMPOSITE, "Name") => Value::from("AYN Odin 3"),
                    (DEVICE, COMPOSITE, "TargetDevices") => Value::from(paths.clone()),
                    _ => panic!("unexpected target read"),
                };
                Ok(OwnedValue::try_from(value)?)
            })).unwrap();
            assert!(!original.owns(&pad) && !original.settling(&pad));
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
        symlink("/dev/input/js0", root.join("fd/1")).unwrap();
        assert!(has_pad(&root).unwrap());
        fs::remove_file(root.join("fd/1")).unwrap();
        symlink("/dev/hidraw2", root.join("fd/1")).unwrap();
        assert!(!has_pad(&root).unwrap(), "hidraw alone is not a standard gamepad");
        let key_dir = root.join("event3/device/capabilities");
        fs::create_dir_all(&key_dir).unwrap();
        let node = Path::new("/dev/input/event3");
        fs::write(key_dir.join("key"), "20000 0").unwrap();
        assert!(!descriptor_is_standard_pad(node, &root), "keyboard only");
        let mut words = vec!["0".to_owned(); 1 + 0x130 / usize::BITS as usize];
        words[0] = format!("{:x}", 1usize << (0x130 % usize::BITS as usize));
        fs::write(key_dir.join("key"), words.join(" ")).unwrap();
        assert!(descriptor_is_standard_pad(node, &root));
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

    #[test]
    fn parent_readiness_returns_immediately_when_ready_and_backs_off_bounded() {
        // Immediate readiness performs zero delay polls.
        let mut sleeps = Vec::new();
        let ready = wait_for_parent_ready(
            &[25, 50, 100],
            |ms| {
                sleeps.push(ms);
                Ok(false)
            },
            || Ok(true),
        )
        .unwrap();
        assert!(ready);
        assert_eq!(sleeps, vec![0]);

        // Delayed readiness backs off only until ready.
        sleeps.clear();
        let mut checks = 0usize;
        let ready = wait_for_parent_ready(
            &[25, 50, 100],
            |ms| {
                sleeps.push(ms);
                Ok(false)
            },
            || {
                checks += 1;
                Ok(checks >= 3)
            },
        )
        .unwrap();
        assert!(ready);
        assert_eq!(sleeps, vec![0, 25, 50]);

        // Stop signal aborts bounded polling early.
        sleeps.clear();
        let ready = wait_for_parent_ready(
            &[25, 50, 100],
            |ms| {
                sleeps.push(ms);
                Ok(ms == 25)
            },
            || Ok(false),
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(sleeps, vec![0, 25]);

        // Exhausting the bounded schedule returns false without hanging.
        sleeps.clear();
        let ready = wait_for_parent_ready(
            &[25, 50],
            |ms| {
                sleeps.push(ms);
                Ok(false)
            },
            || Ok(false),
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(sleeps, vec![0, 25, 50]);
    }

    #[test]
    fn read_when_ready_and_confirm_return_immediately_or_retry_bounded() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let original = odin(&ORIGINAL);

        // read_when_ready retries transient startup error and succeeds on attempt 2.
        let attempts = std::cell::Cell::new(0usize);
        let found = rt
            .block_on(Controller::read_when_ready(
                &[1, 1],
                || Ok(false),
                || {
                    let n = attempts.get();
                    attempts.set(n + 1);
                    async move {
                        if n == 0 {
                            Err("not registered yet".into())
                        } else {
                            Ok(odin(&ORIGINAL))
                        }
                    }
                },
            ))
            .unwrap()
            .unwrap();
        assert_eq!(attempts.get(), 2);
        assert!(found.matches(&ORIGINAL));

        // confirm_with confirms immediately on attempt 0 when targets are already active.
        let confirm_calls = std::cell::Cell::new(0usize);
        let act = rt
            .block_on(original.confirm_with(
                &[0, 1, 1],
                || Ok(false),
                || {
                    confirm_calls.set(confirm_calls.get() + 1);
                    async { Ok(odin(&AUGMENTED)) }
                },
            ))
            .unwrap();
        assert_eq!(confirm_calls.get(), 1);
        assert!(matches!(act, Activation::Confirmed(_)));

        // confirm_with retries while settling and confirms once AUGMENTED appears.
        let settle_calls = std::cell::Cell::new(0usize);
        let act = rt
            .block_on(original.confirm_with(
                &[0, 1, 1],
                || Ok(false),
                || {
                    let n = settle_calls.get();
                    settle_calls.set(n + 1);
                    async move {
                        if n == 0 {
                            Ok(odin(&ORIGINAL))
                        } else {
                            Ok(odin(&AUGMENTED))
                        }
                    }
                },
            ))
            .unwrap();
        assert_eq!(settle_calls.get(), 2);
        assert!(matches!(act, Activation::Confirmed(_)));

        // confirm_with returns Pending immediately if watch reports stopped.
        let act = rt
            .block_on(original.confirm_with(&[0, 1], || Ok(true), || async { Ok(odin(&AUGMENTED)) }))
            .unwrap();
        assert!(matches!(act, Activation::Pending));
    }

    #[test]
    fn restart_probe_waits_for_bound_base_or_companion_after_transient_and_partial_reads() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        for (base, augmented) in [(ORIGINAL.as_slice(), AUGMENTED.as_slice()),
            (DS5_BASE.as_slice(), DS5_WITH_COMPANION.as_slice())] {
            let expected = odin(base).companion_targets().unwrap();
            for complete in [base, augmented] {
                let mut partial = odin(&["keyboard", "xb360"]);
                partial.owner = ":1.20".into();
                let mut ready = odin(complete);
                ready.owner = ":1.20".into();
                let mut samples: std::collections::VecDeque<Result<Option<Controller>>> = [
                    Err("composite not registered".into()), Ok(Some(partial)), Ok(Some(ready)),
                ].into();
                let result = rt.block_on(read_restarted_with(":1.20", expected, &[0, 0, 0],
                    RESTART_READ_TIMEOUT, || std::future::ready(samples.pop_front().unwrap())));
                let Some(RestartObservation::Ready(current)) = result else {
                    panic!("exact new owner did not become ready");
                };
                assert!(current.matches(complete));
                assert!(samples.is_empty());
            }
        }
    }

    #[test]
    fn restart_probe_stops_on_later_owner_or_explicit_switch_without_consuming_next_sample() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let original = odin(&ORIGINAL);
        let confirmed = odin(&AUGMENTED);
        let expected = original.companion_targets().unwrap();
        let mut later_owner = odin(&ORIGINAL);
        later_owner.owner = ":1.30".into();
        let mut switched = odin(&DS5_BASE);
        switched.owner = ":1.20".into();
        let mut ambiguous = odin(&["keyboard", "keyboard"]);
        ambiguous.owner = ":1.20".into();
        ambiguous.paths[1] = "/mock/other-keyboard".into();
        for (first, conflict) in [
            (None, false), (Some(later_owner), false), (Some(switched), true), (Some(ambiguous), true),
        ] {
            let mut samples = std::collections::VecDeque::from([Ok(first), Ok(Some(odin(&ORIGINAL)))]);
            let result = rt.block_on(read_restarted_with(":1.20", expected, &[0, 0],
                RESTART_READ_TIMEOUT, || std::future::ready(samples.pop_front().unwrap())));
            if conflict {
                let Some(RestartObservation::Conflict(current)) = result else { panic!("missing conflict"); };
                assert_eq!(
                    original.superseded_by(&confirmed, &current), current.matches(&DS5_BASE),
                    "only the complete explicit face switch proves supersession",
                );
            } else {
                assert!(result.is_none());
            }
            assert_eq!(samples.len(), 1);
        }
    }

    #[test]
    fn restart_probe_deadlines_are_bounded_and_stop_can_drop_an_inflight_read() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let expected = odin(&ORIGINAL).companion_targets().unwrap();
        let attempts = std::cell::Cell::new(0);
        let result = rt.block_on(read_restarted_with(":1.20", expected, &[0, 0], Duration::from_millis(1), || {
            attempts.set(attempts.get() + 1);
            std::future::pending::<Result<Option<Controller>>>()
        }));
        assert!(result.is_none());
        assert_eq!(attempts.get(), 3);
        let hard_bound_ms = RESTART_READY_BACKOFF_MS.iter().sum::<u64>() as u128
            + (RESTART_READY_BACKOFF_MS.len() as u128 + 1) * RESTART_READ_TIMEOUT.as_millis();
        assert_eq!(hard_bound_ms, 10_200);

        attempts.set(0);
        rt.block_on(async {
            let read = read_restarted_with(":1.20", expected, &[0, 0], RESTART_READ_TIMEOUT, || {
                attempts.set(attempts.get() + 1);
                std::future::pending::<Result<Option<Controller>>>()
            });
            tokio::pin!(read);
            tokio::select! {
                biased;
                _ = async {
                    while attempts.get() == 0 { tokio::task::yield_now().await; }
                } => {}
                _ = &mut read => panic!("stop failed to preempt the stalled restart read"),
            }
        });
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn hot_switch_or_restart_cannot_reuse_an_old_companion_receipt() {
        let base = odin(&ORIGINAL);
        let active = odin(&AUGMENTED);
        let mut reordered = odin(&AUGMENTED);
        reordered.targets.reverse();
        reordered.paths.reverse();
        assert!(active.same_snapshot(&reordered));
        assert!(!base.superseded_by(&active, &reordered));
        assert!(!base.superseded_by(&active, &odin(&["keyboard"])));
        assert!(!base.superseded_by(&active, &odin(&["deck-uhid", "keyboard", "xb360"])));
        for next in [odin(&DS5_BASE), odin(&DS5_WITH_COMPANION),
            odin(&["keyboard", "mouse", "touchpad", "xb360"])] {
            assert!(!active.same_snapshot(&next));
            assert!(base.superseded_by(&active, &next));
        }
        let mut replaced = odin(&AUGMENTED);
        replaced.paths[0] = "/mock/reused0".into();
        assert!(!active.same_snapshot(&replaced));
        assert!(base.superseded_by(&active, &replaced));
        reordered.owner = ":1.42".into();
        assert!(!active.same_snapshot(&reordered));
    }

    #[test]
    fn periodic_repair_requires_the_original_bindings_and_missing_companion_only() {
        let active = odin(&AUGMENTED);
        let mut dropped = odin(&ORIGINAL);
        assert!(dropped_owned_companion(&active, &dropped));
        assert!(!dropped_owned_companion(&active, &active));
        dropped.paths[0] = "/foreign/deck".into();
        assert!(!dropped_owned_companion(&active, &dropped));
        dropped = odin(&ORIGINAL); dropped.owner = ":1.77".into();
        assert!(!dropped_owned_companion(&active, &dropped));
    }

    #[test]
    fn ds5_resume_repairs_only_its_pinned_companion_and_leaves_an_explicit_switch_alone() {
        let base = odin(&DS5_BASE);
        let confirmed = odin(&DS5_WITH_COMPANION);
        assert!(base.owns(&confirmed));
        assert!(base.settling(&odin(&["ds5", "xb360"])));
        assert!(!base.settling(&odin(&["deck-uhid"])));
        assert_eq!(plan_wake_or_restart_reconcile(&base, &confirmed, &base), ReconcilePlan::ReapplyXb360);
        for changed in [odin(&ORIGINAL), odin(&AUGMENTED), odin(&["xb360", "keyboard", "mouse", "touchpad"])] {
            assert_eq!(plan_wake_or_restart_reconcile(&base, &confirmed, &changed), ReconcilePlan::NoOp);
        }
        let mut foreign = odin(&DS5_BASE);
        foreign.paths[0] = "/mock/replacement".into();
        assert_eq!(plan_wake_or_restart_reconcile(&base, &confirmed, &foreign), ReconcilePlan::NoOp);
        let mut restarted = odin(&DS5_WITH_COMPANION);
        restarted.owner = ":1.99".into();
        assert_eq!(plan_wake_or_restart_reconcile(&base, &confirmed, &restarted), ReconcilePlan::RefreshOwner);
    }

    #[test]
    fn m29h_sleep_signal_drop_resubscribes_and_wake_waits_partial_targets() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut signals = SleepSubscription::new();
            let mut subscriptions = std::collections::VecDeque::from([
                None, // logind was unavailable at guard startup
                Some(futures_util::stream::iter([true, false])),
                Some(futures_util::stream::iter([true, false])),
            ]);
            let mut subscribe = || std::future::ready(subscriptions.pop_front().unwrap());

            let mut original = odin(&ORIGINAL);
            let mut confirmed = odin(&AUGMENTED);
            let expected = original.companion_targets().unwrap();
            let attempted_at = Instant::now();
            assert_eq!(signals.next(&mut subscribe).await, None);
            assert!(signals.retry_at >= attempted_at + SLEEP_SUBSCRIBE_RETRY_MIN);
            assert_eq!(signals.backoff, SLEEP_SUBSCRIBE_RETRY_MIN * 2);
            for owner in [":1.10", ":1.20"] {
                // Advance the retry deadline without sleeping a wall-clock second.
                signals.retry_at = Instant::now();
                assert_eq!(signals.next(&mut subscribe).await, None); // stream acquired
                assert_eq!(signals.next(&mut subscribe).await, Some(true));
                assert_eq!(signals.next(&mut subscribe).await, Some(false));

                let mut partial = odin(&["keyboard"]);
                partial.owner = owner.into();
                let mut ready = odin(&ORIGINAL);
                ready.owner = owner.into();
                let mut snapshots = std::collections::VecDeque::from([
                    Ok(Some(partial)), Ok(Some(ready)),
                ]);
                let Some(RestartObservation::Ready(current)) = read_settled_targets_with(
                    None, expected, &[0], RESTART_READ_TIMEOUT,
                    || std::future::ready(snapshots.pop_front().unwrap()),
                ).await else {
                    panic!("wake failed to wait for the complete target set");
                };
                assert!(snapshots.is_empty());
                assert_eq!(plan_wake_or_restart_reconcile(&original, &confirmed, &current),
                    ReconcilePlan::ReapplyXb360);
                original = current;
                confirmed.owner = owner.into();

                let ended_at = Instant::now();
                assert_eq!(signals.next(&mut subscribe).await, None); // stream ended
                assert!(signals.stream.is_none());
                assert!(signals.retry_at >= ended_at + SLEEP_SUBSCRIBE_RETRY_MIN);
                assert_eq!(signals.backoff, SLEEP_SUBSCRIBE_RETRY_MIN * 2);
            }
            assert!(subscriptions.is_empty());

            // Do not follow a second owner discovered after a partial wake snapshot.
            let partial = odin(&["keyboard"]);
            let mut different_owner = odin(&ORIGINAL);
            different_owner.owner = ":1.51".into();
            let mut snapshots = std::collections::VecDeque::from([
                Ok(Some(partial)), Ok(Some(different_owner)),
            ]);
            assert!(read_settled_targets_with(
                None, expected, &[0], RESTART_READ_TIMEOUT,
                || std::future::ready(snapshots.pop_front().unwrap()),
            ).await.is_none());
            assert!(snapshots.is_empty());
        });
    }

    #[test]
    fn m29h_reapply_confirm_superseded_retires_session() {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let mut original = odin(&ORIGINAL);
        let mut activation = Activation::Confirmed(odin(&AUGMENTED));
        let mut current = odin(&ORIGINAL);
        current.owner = ":1.20".into();
        let mut external = odin(&DS5_BASE);
        external.owner = current.owner.clone();
        let external_owner = external.owner.clone();
        let mut readback = Some(external);
        let confirmation = rt.block_on(current.confirm_with(
            &[0], || Ok(false),
            || std::future::ready(Ok(readback.take().expect("one synthetic readback"))),
        )).unwrap();
        assert!(matches!(confirmation, Activation::Superseded));
        assert!(!apply_reapply_confirmation(&mut original, &mut activation, current, confirmation));
        assert!(matches!(activation, Activation::Superseded));
        assert_ne!(original.owner, external_owner, "a conflicting target is not owned");
    }

    #[test]
    fn wake_and_restart_reconcile_plan_reapplies_dropped_xb360_and_refreshes_owner() {
        let dropped = odin(&ORIGINAL);
        assert_eq!(
            plan_wake_or_restart_reconcile(&odin(&ORIGINAL), &odin(&AUGMENTED), &dropped),
            ReconcilePlan::ReapplyXb360
        );

        let healthy_same_owner = odin(&AUGMENTED);
        assert_eq!(
            plan_wake_or_restart_reconcile(&odin(&ORIGINAL), &odin(&AUGMENTED), &healthy_same_owner),
            ReconcilePlan::NoOp
        );

        let mut healthy_new_owner = odin(&AUGMENTED);
        healthy_new_owner.owner = ":1.99".into();
        assert_eq!(
            plan_wake_or_restart_reconcile(&odin(&ORIGINAL), &odin(&AUGMENTED), &healthy_new_owner),
            ReconcilePlan::RefreshOwner
        );

        let custom = odin(&["ds5", "keyboard", "mouse"]);
        assert_eq!(
            plan_wake_or_restart_reconcile(&odin(&ORIGINAL), &odin(&AUGMENTED), &custom),
            ReconcilePlan::NoOp
        );
    }
}
