//! System power actions (lock, sleep, restart, shut down) through logind.
//!
//! The UI only reads [`PowerStatus`] snapshots and submits explicit requests.
//! A dedicated worker thread owns the bus and executes one request at a time.
//! Every action is re-checked before it is sent, no action is retried
//! automatically, and a sleep/disconnect generation drops queued work and
//! late results. Real D-Bus calls exist only on Linux; tests inject a [`Bus`]
//! double, so no real session, bus or power operation is touched.

use std::collections::VecDeque;

use std::path::{Path, PathBuf};

/// Read-only local session witness for the explicit native discussion
/// visit. A successful power capability query is not this witness.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::bigpicture) struct DiscussionLocalSession {
    // Opaque bus owner/session object identity, never exposed as user text.
    owner: String,
    session: String,
    active: bool,
    remote: bool,
    locked: bool,
}
impl DiscussionLocalSession {
    pub(in crate::bigpicture) fn is_clear(&self) -> bool {
        self.active && !self.remote && !self.locked
    }
}

#[cfg(target_os = "linux")]
pub(in crate::bigpicture) async fn read_discussion_local_session() -> Option<DiscussionLocalSession> {
    live::read_discussion_local_session().await.ok()
}

#[cfg(not(target_os = "linux"))]
pub(in crate::bigpicture) async fn read_discussion_local_session() -> Option<DiscussionLocalSession> {
    // No independently authenticated local lock/session source on this host.
    None
}

/// The existing ROOT battery banner owns its own cancel target. Reserve the
/// area which was actually laid out, rather than infer a countdown from a
/// battery percentage or reroute any of the power-state transitions.
pub(crate) fn critical_countdown_rect(ctx: &egui::Context) -> Option<egui::Rect> {
    let id = egui::Id::unique("critical-battery-sleep-banner");
    let layer = egui::LayerId::new(egui::Order::Foreground, id);
    let rect = ctx.memory(|memory| {
        memory.areas().is_visible(&layer).then(|| memory.area_rect(id)).flatten()
    })?;
    let rect = rect.intersect(ctx.content_rect());
    (rect.is_finite() && rect.is_positive()).then_some(rect)
}

#[cfg(test)]
#[test]
fn w12_critical_battery_reserves_only_its_rendered_surface() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let id = egui::Id::unique("critical-battery-sleep-banner");
    let mut rectangle = None;
    for _ in 0..2 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::Area::new(id).order(egui::Order::Foreground).fade_in(false)
                .fixed_pos(egui::pos2(60.0, 160.0)).show(ui.ctx(), |ui| {
                    ui.allocate_space(egui::vec2(240.0, 52.0));
                });
            rectangle = critical_countdown_rect(ui.ctx());
        });
        textures.finish(&mut out);
    }
    assert_eq!(rectangle.unwrap().size(), egui::vec2(240.0, 52.0));
    for _ in 0..2 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| rectangle = critical_countdown_rect(ui.ctx()));
        textures.finish(&mut out);
    }
    assert!(rectangle.is_none());
}

/// Resolve the *running bundle's* launcher, never an arbitrary command from the environment.
pub(crate) fn managed_desktop_switch_target() -> Option<(PathBuf, PathBuf)> {
    #[cfg(target_os = "linux")]
    {
        let launcher = PathBuf::from(std::env::var_os("AURORA_SESSION_LAUNCHER")?);
        let handoff = PathBuf::from(std::env::var_os("AURORA_SESSION_HANDOFF")?);
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        if unsafe { libc::geteuid() } == 0
            || std::env::var_os("AURORA_ISOLATED_PROBE").is_some()
            || std::env::var_os("AURORA_WAYLAND_PROBE").is_some()
            || std::env::var("AURORA_DESKTOP_FALLBACK_ACTIVE").as_deref() == Ok("1")
            || !managed_session::valid(&std::env::current_exe().ok()?, &runtime, &launcher, &handoff)
        {
            return None;
        }
        Some((launcher, handoff))
    }
    #[cfg(not(target_os = "linux"))]
    { None }
}

#[cfg(target_os = "linux")]
mod managed_session {
    use super::Path;
    use std::fs::{self, Metadata, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    fn safe_dirs(path: &Path, uid: u32) -> bool {
        path.is_absolute() && fs::canonicalize(path).is_ok_and(|canonical| canonical == path)
            && path.ancestors().all(|p| fs::symlink_metadata(p).is_ok_and(|m|
                m.is_dir() && (m.uid() == 0 || m.uid() == uid)
                    && (m.mode() & 0o022 == 0 || (m.uid() == 0 && m.mode() & 0o1000 != 0))))
    }
    fn private_dir(path: &Path, uid: u32) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o777 == 0o700)
    }

    // Never open a link, block on a non-regular marker, or read an unbounded file.
    fn marker(path: &Path, expected: &[u8], links: u64) -> Option<Metadata> {
        let file = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path).ok()?;
        let m = file.metadata().ok()?;
        let uid = unsafe { libc::geteuid() };
        if !m.is_file() || m.uid() != uid || m.mode() & 0o022 != 0
            || m.nlink() != links || m.len() != expected.len() as u64 { return None; }
        let mut bytes = Vec::new();
        file.take(expected.len() as u64 + 1).read_to_end(&mut bytes).ok()?;
        (bytes == expected).then_some(m)
    }

    pub(super) fn valid(exe: &Path, runtime: &Path, launcher: &Path, handoff: &Path) -> bool {
        let uid = unsafe { libc::geteuid() };
        let Some(bundle) = exe.parent() else { return false };
        let suffix = handoff.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("aurora-return."));
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_launcher) = std::ffi::CString::new(launcher.as_os_str().as_bytes()) else { return false };
        launcher == bundle.join("launch-aurora") && safe_dirs(bundle, uid)
            && unsafe { libc::faccessat(libc::AT_FDCWD, c_launcher.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == 0
            && fs::symlink_metadata(launcher).is_ok_and(|m| m.is_file() && (m.uid() == 0 || m.uid() == uid)
                && m.mode() & 0o111 != 0 && m.mode() & 0o6022 == 0 && m.nlink() == 1)
            && handoff.parent() == Some(runtime) && suffix.is_some_and(|s|
                s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
            && safe_dirs(runtime, uid) && private_dir(runtime, uid) && private_dir(handoff, uid)
            && return_ready(handoff)
            && marker(&handoff.join("to-plasma"), b"plasma\n", 1).is_some()
    }

    // A returned launcher owns input only after the wrapper consumed Plasma's
    // previous choice. Reject dangling links and unreadable markers as well.
    pub(super) fn return_ready(handoff: &Path) -> bool {
        marker(&handoff.join("phase"), b"aurora\n", 1).is_some()
            && marker(&handoff.join("to-aurora"), b"aurora\n", 1).is_some()
            && fs::symlink_metadata(handoff.join("next"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }

    pub(super) fn published(handoff: &Path) -> bool {
        // A successful helper exit alone is not a live Aurora -> Plasma receipt.
        // Recheck the private session and phase after the helper returns.
        let uid = unsafe { libc::geteuid() };
        if !private_dir(handoff, uid)
            || !handoff.parent().is_some_and(|dir| safe_dirs(dir, uid) && private_dir(dir, uid))
            || marker(&handoff.join("phase"), b"aurora\n", 1).is_none()
        {
            return false;
        }
        // The bundle publishes a hard link, not just a caller-provided string.
        let a = marker(&handoff.join("to-plasma"), b"plasma\n", 2);
        let b = marker(&handoff.join("next"), b"plasma\n", 2);
        matches!((a,b), (Some(a), Some(b)) if (a.dev(),a.ino()) == (b.dev(),b.ino()))
    }
}

// The existing guard's pause is bounded and does not return its ACK status.
// Read the live property on the same unique daemon owner before publishing.
#[cfg(target_os = "linux")]
async fn desktop_intercept_mode() -> Option<u32> {
    use zbus::{Connection, Proxy, proxy::{CacheProperties, MethodFlags}, zvariant::OwnedValue};
    const BUS: &str = "org.shadowblip.InputPlumber";
    let bus = Connection::system().await.ok()?;
    let dbus = zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination("org.freedesktop.DBus").ok()?.path("/org/freedesktop/DBus").ok()?
        .interface("org.freedesktop.DBus").ok()?.cache_properties(CacheProperties::No).build().await.ok()?;
    let flags = MethodFlags::NoAutoStart;
    let owner: String = dbus.call_with_flags("GetNameOwner", flags.into(), &(BUS,)).await.ok()??;
    if !owner.starts_with(':') { return None; }
    let props = zbus::proxy::Builder::<Proxy>::new(&bus).destination(owner.as_str()).ok()?
        .path("/org/shadowblip/InputPlumber/CompositeDevice0").ok()?
        .interface("org.freedesktop.DBus.Properties").ok()?.cache_properties(CacheProperties::No).build().await.ok()?;
    let mode: OwnedValue = props.call_with_flags("Get", flags.into(),
        &("org.shadowblip.Input.CompositeDevice", "InterceptMode")).await.ok()??;
    let still_owner: String = dbus.call_with_flags("GetNameOwner", flags.into(), &(BUS,)).await.ok()??;
    if still_owner != owner { return None; }
    u32::try_from(mode).ok()
}

pub(crate) fn desktop_mode_receipt(rt: &tokio::runtime::Runtime) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let limit = std::time::Duration::from_millis(350);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let mode = tokio::time::timeout(limit, desktop_intercept_mode()).await.ok().flatten();
            let _ = tx.send(mode);
        });
        rx.recv_timeout(limit).ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = rt; None }
}

// Check the same live phase again after the controller pause/readback: either
// step can outlive a cancel, a phase change, or a competing publication.
#[cfg(any(test, target_os = "linux"))]
fn guarded_desktop_handoff(
    valid: impl Fn() -> bool,
    pause_and_read_mode: impl FnOnce() -> Option<u32>,
    publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if !valid() || pause_and_read_mode() != Some(0) || !valid() {
        return Err("Unavailable".into());
    }
    publish()
}

/// Publish the fixed choice with the existing non-clobbering helper.
pub(crate) fn request_managed_desktop_switch(
    launcher: &Path, handoff: &Path, pause_and_read_mode: impl FnOnce() -> Option<u32>,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let valid = || managed_desktop_switch_target()
            .is_some_and(|(l, h)| l.as_path() == launcher && h.as_path() == handoff);
        guarded_desktop_handoff(valid, pause_and_read_mode, || {
            let runtime = handoff.parent().ok_or("Unavailable")?;
            let status = std::process::Command::new(launcher).arg("--switch-to-desktop").arg(handoff)
                .env_clear().env("PATH", "/usr/bin:/bin").env("XDG_RUNTIME_DIR", runtime)
                .stdin(std::process::Stdio::null()).status().map_err(|_| "Unavailable".to_owned())?;
            if status.success() && managed_session::published(handoff) { Ok(()) } else { Err("Unavailable".into()) }
        })
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = (launcher, handoff, pause_and_read_mode); Err("Unavailable".into()) }
}

#[test]
fn a04_managed_desktop_switch_verifies_phase_and_releases_controller_before_handoff() {
    use std::cell::{Cell, RefCell};
    for (entry, after_pause, mode, expected) in [
        (false, true, Some(0), false), (true, false, Some(0), false),
        (true, true, None, false), (true, true, Some(2), false), (true, true, Some(0), true),
    ] {
        let phase_ok = Cell::new(entry);
        let trace = RefCell::new(Vec::new());
        let result = guarded_desktop_handoff(
            || { trace.borrow_mut().push("phase/next"); phase_ok.get() },
            || { trace.borrow_mut().push("pause/read"); phase_ok.set(after_pause); mode },
            || { trace.borrow_mut().push("publish"); Ok(()) },
        );
        assert_eq!(result.is_ok(), expected);
        assert_eq!(trace.borrow().contains(&"publish"), expected);
        if expected { assert_eq!(&*trace.borrow(), &["phase/next", "pause/read", "phase/next", "publish"]); }
        if !entry { assert_eq!(&*trace.borrow(), &["phase/next"]); }
    }
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};


#[cfg(all(test, target_os = "linux"))]
#[test]
fn managed_switch_rejects_foreign_or_linked_targets_and_checks_publication() {
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bundle = root.join("bundle");
    let runtime = root.join("run");
    let dir = runtime.join("aurora-return.A12b3C");
    for p in [&root, &bundle, &runtime, &dir] {
        if p != &root { fs::create_dir(p).unwrap(); }
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let exe = bundle.join("aurora");
    let launcher = bundle.join("launch-aurora");
    fs::write(&launcher, b"fixture: never executed").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let phase = dir.join("phase");
    let plasma = dir.join("to-plasma");
    fs::write(&phase, b"aurora\n").unwrap();
    fs::write(&plasma, b"plasma\n").unwrap();
    let aurora = dir.join("to-aurora");
    fs::write(&aurora, b"aurora\n").unwrap();
    for p in [&phase, &plasma, &aurora] { fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap(); }
    let valid = || managed_session::valid(&exe, &runtime, &launcher, &dir);
    assert!(valid());
    assert!(!managed_session::valid(&exe, &runtime, Path::new("launch-aurora"), &dir));
    assert!(!managed_session::valid(&exe, &runtime, &root.join("launch-aurora"), &dir));
    let alias = runtime.join("aurora-return.ABCDEF");
    symlink(&dir, &alias).unwrap();
    assert!(!managed_session::valid(&exe, &runtime, &launcher, &alias));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!valid());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&phase, b"plasma\n").unwrap();
    assert!(!valid());
    fs::write(&phase, b"aurora\n").unwrap();
    assert!(!managed_session::published(&dir));
    fs::hard_link(&plasma, dir.join("next")).unwrap();
    assert!(managed_session::published(&dir));
    fs::write(&phase, b"plasma\n").unwrap();
    assert!(!managed_session::published(&dir));
    fs::write(&phase, b"aurora\n").unwrap();
    assert!(!valid()); // pending request may not be sent twice
    fs::remove_file(dir.join("next")).unwrap();
    fs::rename(&launcher, bundle.join("real")).unwrap();
    symlink(bundle.join("real"), &launcher).unwrap();
    assert!(!valid());
}

/// The actions offered, in menu order. Lock is per session; the rest are
/// system-wide logind operations.
pub(crate) const ACTIONS: [PowerAction; 4] =
    [PowerAction::Lock, PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PowerAction {
    Lock,
    Sleep,
    Restart,
    ShutDown,
}

impl PowerAction {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Lock => 0,
            Self::Sleep => 1,
            Self::Restart => 2,
            Self::ShutDown => 3,
        }
    }
}

/// Why an action cannot be offered. These are user-visible causes, not bus
/// error names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// `Can*` answered `na`, or the operation/method does not exist.
    Unsupported,
    /// This session has no screen-lock support (`CanLock` false/missing).
    LockUnsupported,
    /// `CanLock` is true, but this build has no verified handler that would
    /// actually lock the screen. `Session.Lock` is only a signal; sending it
    /// without a handler would silently do nothing, so Lock is not offered.
    LockHandlerMissing,
    /// `Can*` answered `no`; the policy does not allow this user.
    NotPermitted,
    /// `Can*` reported an inhibitor, or the system refused due to one.
    Inhibited,
    /// `GetSessionByPID` found no login session for Aurora.
    NoSession,
    /// logind is absent, untrusted, or the bus/socket is unreachable.
    LoginUnavailable,
    /// A request to the system did not finish within its budget.
    Timeout,
    /// The reply did not match any known capability value.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    /// Supported and allowed without an interactive prompt.
    Ready,
    /// Supported, but polkit may ask for authorization. Still offered; the
    /// call passes `interactive=true` and the system keeps the final say.
    Challenge,
    Blocked(Blocked),
}

impl Availability {
    pub(crate) fn is_available(self) -> bool {
        matches!(self, Self::Ready | Self::Challenge)
    }
}

/// The only screen-lock handler that would be safe to use would have to prove
/// it actually locks the session (for example by setting `LockedHint` and
/// blocking input, or through a tested locker readiness protocol). `CanLock`
/// only says the session *class* has a lock-screen concept; it does not prove
/// that anything listens to the logind `Lock` signal. No such verified handler
/// is integrated in this build, so never expose Lock even if a bus or test
/// double reports `CanLock = true`.
///
/// Future integration: verify the handler on the target Odin session, keep the
/// write behind that verified path, and only then make this function pass Lock
/// through. Until then Lock is disabled with a visible, truthful reason.
pub(crate) fn effective_availability(action: PowerAction, availability: Availability) -> Availability {
    if action == PowerAction::Lock && availability.is_available() {
        Availability::Blocked(Blocked::LockHandlerMissing)
    } else {
        availability
    }
}

fn normalized_actions(mut actions: [Availability; 4]) -> [Availability; 4] {
    let lock = PowerAction::Lock.index();
    actions[lock] = effective_availability(PowerAction::Lock, actions[lock]);
    actions
}

/// Metadata a verified D-Bus reply must match before it is trusted. Kept
/// independent of zbus so the rejection rules can be tested on every host;
/// the Linux adapter maps incoming `zbus::Message`s to this shape.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyKind {
    MethodReturn,
    Error,
    Other,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReplyMeta<'a> {
    pub serial: Option<u32>,
    pub sender: Option<&'a str>,
    pub kind: ReplyKind,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyVerdict {
    Ignore,
    Accept,
}

/// Only a reply with the exact serial and the expected sender is trusted.
/// A forged success or forged error from any other sender is ignored; it can
/// neither succeed nor fail the request. A forged reply alone therefore ends
/// in the caller's timeout/unknown state, never in a false result.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn reply_verdict(expected_sender: &str, expected_serial: u32, reply: &ReplyMeta<'_>) -> ReplyVerdict {
    if reply.serial != Some(expected_serial) || reply.sender != Some(expected_sender) {
        return ReplyVerdict::Ignore;
    }
    match reply.kind {
        ReplyKind::MethodReturn | ReplyKind::Error => ReplyVerdict::Accept,
        ReplyKind::Other => ReplyVerdict::Ignore,
    }
}

/// A request that was attempted and did not complete. `Blocked` covers a
/// preflight capability change; the rest come from the system reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Blocked(Blocked),
    /// The system required interactive authorization, but it could not be
    /// obtained (for example, no polkit agent in this session).
    AuthorizationRequired,
    /// A polkit prompt was dismissed.
    AuthorizationCancelled,
    /// `AccessDenied` / `NotAuthorized` / `AuthFailed`; policy or inhibitor.
    NotAuthorized,
    /// Any other refusal; no automatic retry.
    Failed,
    /// The write was sent, but its outcome could not be confirmed (timeout,
    /// connection loss, or a forged reply that was ignored). The action may
    /// still complete; callers must not treat this as a failure or retry.
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The system accepted the request. This is not a claim that the device
    /// has already suspended or powered off.
    Accepted(PowerAction),
    Failed(PowerAction, Failure),
    /// The request may still complete, but no confirmed result is available.
    Unknown(PowerAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub actions: [Availability; 4],
}

/// Read-only state rendered by the power menu. A confirmation is only valid
/// while `confirm_availability` returns `Ready`/`Challenge` for its action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PowerStatus {
    /// True only where the logind implementation is compiled in (or a test
    /// bus is injected). Other platforms keep the existing power menu.
    pub supported: bool,
    pub loading: bool,
    pub capabilities: Option<Capabilities>,
    pub in_flight: Option<PowerAction>,
    /// A write was sent and its outcome is unknown. All system power actions
    /// remain blocked to avoid duplicating a pending request. A confirmed
    /// wake reconciles Sleep only; restart/shutdown stay blocked until Aurora restarts.
    pub indeterminate: Option<PowerAction>,
    pub outcome: Option<Outcome>,
}

impl PowerStatus {
    fn enabled(&self) -> bool {
        self.supported && !self.loading && self.in_flight.is_none() && self.indeterminate.is_none()
    }

    /// Current capability for showing an action row or its reason. Stale
    /// values stay hidden while a fresh query is in flight.
    pub(crate) fn availability(&self, action: PowerAction) -> Option<Availability> {
        (!self.loading && self.supported)
            .then(|| {
                self.capabilities
                    .as_ref()
                    .map(|caps| effective_availability(action, caps.actions[action.index()]))
            })
            .flatten()
    }

    /// Capability a confirmation may be bound to. `None` while loading or
    /// busy, so an old confirmation is revoked rather than trusted.
    pub(crate) fn confirm_availability(&self, action: PowerAction) -> Option<Availability> {
        self.enabled().then(|| self.availability(action)).flatten()
    }
}

/// A synchronous bus double point. The production implementation is
/// [`live::LiveBus`]; tests supply a fake that records every call.
pub(crate) trait Bus {
    fn availability(&mut self, action: PowerAction) -> Availability;
    fn perform(&mut self, action: PowerAction) -> Result<(), Failure>;

    /// Use the decision at the final send boundary, after any preparation.
    fn perform_checked(&mut self, action: PowerAction, before_send: &(dyn Fn() -> bool + Sync)) -> Result<(), Failure> {
        if !before_send() {
            return Err(Failure::AuthorizationCancelled);
        }
        self.perform(action)
    }
}

/// Single entry returned by `org.freedesktop.login1.Manager.ListInhibitors`.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InhibitorEntry {
    pub what: String,
    pub who: String,
    pub why: String,
    pub mode: String,
    pub uid: u32,
    pub pid: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl InhibitorEntry {
    pub(crate) fn blocks_sleep(&self) -> bool {
        matches!(self.mode.trim().to_ascii_lowercase().as_str(), "block" | "block-weak")
            && self
                .what
                .split(':')
                .any(|tok| tok.trim().eq_ignore_ascii_case("sleep"))
    }

    pub(crate) fn is_aurora_self(&self, self_pid: u32) -> bool {
        self.who == "Aurora" && self.pid == self_pid
    }
}

/// A measured input source, separate from the profile's stored timer values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdlePowerSource {
    Ac,
    Battery,
}

impl IdlePowerSource {
    pub(crate) fn timers(self, policy: super::display_ergonomics::PowerSleepPolicy) -> (u16, u16) {
        let policy = policy.sanitized();
        let on_ac = self == Self::Ac;
        (policy.dim_mins_for(on_ac), policy.sleep_mins_for(on_ac))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn parse_idle_power_source(raw: &str) -> Option<IdlePowerSource> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "online" | "on-line" | "on" | "ac" | "connected" | "1" => Some(IdlePowerSource::Ac),
        "offline" | "off-line" | "off" | "battery" | "disconnected" | "0" => {
            Some(IdlePowerSource::Battery)
        }
        _ => None,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IdleLockScope {
    pub(crate) idle: bool,
    pub(crate) sleep: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn read_own_idle_lock_scope(
    inhibitors: &[InhibitorEntry],
    pid: u32,
    uid: u32,
) -> IdleLockScope {
    let mut scope = IdleLockScope::default();
    for entry in inhibitors {
        // The periodic sleep-delay lease has the same owner/name, but is
        // not a keep-awake lock. Unrelated users and processes never count.
        if entry.is_aurora_self(pid) && entry.uid == uid && entry.mode == "block" {
            for token in entry.what.split(':') {
                scope.idle |= token == "idle";
                scope.sleep |= token == "sleep";
            }
        }
    }
    scope
}

/// Settings-only readback: publish the firmware AC sample as soon as it
/// arrives, independently of logind's observed locks. Neither read is a
/// runtime policy decision or proof that a sleep/brightness action ran.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) async fn read_idle_policy(
    publish_source: impl FnOnce(Option<IdlePowerSource>) + Send,
    publish_lock: impl FnOnce(Result<IdleLockScope, Failure>) + Send,
) {
    let source = async move {
        let source = tokio::task::spawn_blocking(live::read_settings_power_source).await;
        publish_source(source.ok().flatten());
    };
    let lock = async move {
        publish_lock(live::read_settings_idle_lock().await);
    };
    tokio::join!(source, lock);
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn m6_idle_policy_readback_future_is_send_without_polling() {
    fn require_send(_: impl std::future::Future + Send) {}
    // Constructing and dropping the future never touches firmware or D-Bus.
    require_send(read_idle_policy(|_| {}, |_| {}));
}

/// Resolve `CanSuspend` availability while ensuring Aurora's own `"Aurora"`
/// keep-alive inhibitor never self-disables the Power Menu `Sleep` button.
/// Only foreign blocking sleep inhibitors report `Blocked::Inhibited`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn resolve_suspend_inhibitor_availability(
    can_suspend_raw: &str,
    inhibitors: &[InhibitorEntry],
    self_pid: u32,
) -> Availability {
    let base = capability_from_str(can_suspend_raw);
    if base != Availability::Blocked(Blocked::Inhibited) {
        return base;
    }
    let has_foreign_sleep_block = inhibitors
        .iter()
        .any(|entry| entry.blocks_sleep() && !entry.is_aurora_self(self_pid));
    if has_foreign_sleep_block {
        return Availability::Blocked(Blocked::Inhibited);
    }
    let has_own_sleep_block = inhibitors
        .iter()
        .any(|entry| entry.blocks_sleep() && entry.is_aurora_self(self_pid));
    if !has_own_sleep_block {
        return Availability::Blocked(Blocked::Inhibited);
    }
    match can_suspend_raw.trim().to_ascii_lowercase().as_str() {
        "challenge-inhibitor-blocked" => Availability::Challenge,
        "inhibited" | "inhibitor-blocked" => Availability::Ready,
        // Do not upgrade an unrecognized future capability to "Ready".
        _ => Availability::Blocked(Blocked::Inhibited),
    }
}

/// Translate the `Can*` string returned by logind. Older logind only uses
/// `na`/`yes`/`no`/`challenge`; newer versions add inhibitor states.
pub(crate) fn capability_from_str(value: &str) -> Availability {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "yes" => Availability::Ready,
        "challenge" => Availability::Challenge,
        "na" => Availability::Blocked(Blocked::Unsupported),
        "no" => Availability::Blocked(Blocked::NotPermitted),
        "inhibited" | "inhibitor-blocked" | "challenge-inhibitor-blocked" => {
            Availability::Blocked(Blocked::Inhibited)
        }
        other if other.contains("inhibit") => Availability::Blocked(Blocked::Inhibited),
        _ => Availability::Blocked(Blocked::Unknown),
    }
}

/// Map a D-Bus error name (and its human detail) to a user-visible cause.
/// Shared by the live adapter and unit tests; never treats a refusal as
/// success, and never suggests bypassing polkit or inhibitors.
pub(crate) fn classify_error_name(name: &str, detail: Option<&str>) -> Failure {
    let name = name.trim().to_ascii_lowercase();
    let detail = detail.unwrap_or_default().to_ascii_lowercase();
    if name.contains("interactiveauthorizationrequired")
        || detail.contains("interactive authentication required")
        || detail.contains("interactive authorization required")
    {
        return Failure::AuthorizationRequired;
    }
    if name.contains("cancelled") || name.contains("canceled") || detail.contains("cancel") {
        return Failure::AuthorizationCancelled;
    }
    // A block inhibitor must not be mistaken for an ordinary policy denial.
    if name.contains("inhibit") || detail.contains("inhibit") {
        return Failure::Blocked(Blocked::Inhibited);
    }
    if name.contains("nosessionforpid") || name.contains("nosuchsession") {
        return Failure::Blocked(Blocked::NoSession);
    }
    if name.contains("notsupported")
        || name.contains("unknownmethod")
        || name.contains("unknowninterface")
        || name.contains("unknownproperty")
        || detail.contains("unknown property")
    {
        return Failure::Blocked(Blocked::Unsupported);
    }
    if name.contains("accessdenied")
        || name.contains("authfailed")
        || name.contains("notauthorized")
        || name.contains("insufficientpermissions")
    {
        return Failure::NotAuthorized;
    }
    if name.contains("timeout") || name.contains("timedout") {
        return Failure::Blocked(Blocked::Timeout);
    }
    if name.contains("serviceunknown")
        || name.contains("namehasnoowner")
        || name.contains("spawn")
        || name.contains("disconnected")
        || name.contains("noreply")
    {
        return Failure::Blocked(Blocked::LoginUnavailable);
    }
    Failure::Failed
}

/// Returns `true` if `path` targets an NPU / `vela-npu` / Odin 3 NPU power knob.
/// System power and performance controls must never write to any matching path.
#[cfg(test)]
pub(crate) fn is_forbidden_npu_power_path(path: &str) -> bool {
    let low = path.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    [
        "vela-npu",
        "vela_npu",
        "odin3-npu",
        "odin3_npu",
        "odin-npu",
        "odin_npu",
        "npu-power",
        "npu_power",
        "qcom-npu",
        "/npu/",
        "fastdsp",
        "cdsp",
        "adsp",
    ]
    .iter()
    .any(|needle| low.contains(needle))
        || low.ends_with("/npu")
        || low == "npu"
}

/// Active or queued download identifier that invalidates stale destructive
/// confirmations when a new download starts or changes.
pub(crate) fn active_download_id(state: &client::State) -> Option<model::AppId> {
    state
        .downloads
        .values()
        .filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
        .map(|d| d.app_id)
        .min()
        .or_else(|| state.download_queue.first().copied())
}

/// Bind destructive consent to transfer identity/liveness, not progress bytes,
/// collection iteration order, or just the lowest app ID and item count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DownloadConsent {
    worker: Option<(model::AppId, u64)>,
    rows: Vec<(model::AppId, bool, bool, bool)>,
    queued: Vec<model::AppId>,
}

impl DownloadConsent {
    pub(crate) fn capture(state: &client::State) -> Self {
        use model::DownloadPhase::{Done, Failed, Queued};
        let mut rows: Vec<_> = state.downloads.values()
            .filter(|d| !matches!(d.phase, Done | Failed))
            .map(|d| (d.app_id, d.paused, d.phase == Queued, d.phase == model::DownloadPhase::Downloading)).collect();
        rows.sort_unstable();
        let mut queued = state.download_queue.clone();
        queued.sort_unstable();
        queued.dedup();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker = state.held.worker();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker = None;
        Self { worker, rows, queued }
    }

    /// Recheck at frame review AND at activation; the latter closes the gap
    /// if a paused job resumes between those two observations.
    pub(crate) fn recheck(&self, live: &Self, invalidate: impl FnOnce()) -> bool {
        if self == live { return true; }
        invalidate();
        false
    }

    pub(crate) fn recheck_modal(&self, state: &client::State, modal: &mut ConfirmModal) -> bool {
        self.recheck(&Self::capture(state), || modal.cancel()) && !modal.is_invalidated()
    }
}

/// The authoritative session projection supplied by ROOT, not by the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PowerReviewScope {
    pub account: model::SteamId,
    pub login_generation: u64,
    pub playing_revision: u64,
    /// Exact launch instance (not AppId alone).
    pub playing_instance: Option<(model::AppId, u64)>,
    pub download_consent_version: u64,
    pub download_consent: DownloadConsent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerReviewRejection {
    StaleReview,
    Revoked,
    AlreadySubmitted,
    Unavailable,
    Blocked(Blocked),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewStage {
    Open,
    Queued,
    Dispatched,
    Rejected(PowerReviewRejection),
}

/// Action-specific ticket. Clones share one submission and one revocation.
#[derive(Clone)]
pub(crate) struct PowerReview {
    action: PowerAction,
    scope: Arc<PowerReviewScope>,
    capability_generation: u64,
    gate_generation: u64,
    availability: Availability,
    stage: Arc<Mutex<ReviewStage>>,
}

impl std::fmt::Debug for PowerReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PowerReview").field("action", &self.action).finish_non_exhaustive()
    }
}

impl PartialEq for PowerReview {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.stage, &other.stage)
    }
}

impl Eq for PowerReview {}

impl PowerReview {
    fn stage(&self) -> MutexGuard<'_, ReviewStage> {
        self.stage.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reject(&self, reason: PowerReviewRejection) {
        let mut stage = self.stage();
        if matches!(*stage, ReviewStage::Open | ReviewStage::Queued) {
            *stage = ReviewStage::Rejected(reason);
        }
    }

    /// Cancel even an enqueued copy, but never claim to retract a bus write.
    pub(crate) fn revoke(&self) {
        self.reject(PowerReviewRejection::Revoked);
    }

    /// Definitive no-send receipt, including rejection after queue admission.
    pub(crate) fn rejection(&self) -> Option<PowerReviewRejection> {
        match *self.stage() {
            ReviewStage::Rejected(reason) => Some(reason),
            _ => None,
        }
    }
}

/// Every destructive system or session action that requires an explicit
/// confirmation modal defaulting focus to Cancel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DestructiveAction {
    #[cfg(test)]
    Sleep,
    #[cfg(test)]
    Restart,
    #[cfg(test)]
    PowerOff,
    #[cfg(test)]
    ExitAurora,
    SwitchDesktop,
    SignOut,
}

impl DestructiveAction {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 6] = [
        Self::Sleep,
        Self::Restart,
        Self::PowerOff,
        Self::ExitAurora,
        Self::SwitchDesktop,
        Self::SignOut,
    ];

    pub(crate) const fn power_action(self) -> Option<PowerAction> {
        match self {
            #[cfg(test)]
            Self::Sleep => Some(PowerAction::Sleep),
            #[cfg(test)]
            Self::Restart => Some(PowerAction::Restart),
            #[cfg(test)]
            Self::PowerOff => Some(PowerAction::ShutDown),
            #[cfg(test)]
            Self::ExitAurora => None,
            Self::SignOut | Self::SwitchDesktop => None,
        }
    }
}

/// Focus target inside a destructive confirmation modal. Every destructive
/// modal always opens on `Cancel` and snaps back to `Cancel` on invalidation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConfirmFocus {
    #[default]
    Cancel,
    Confirm,
}

/// Live session, download, and capability context bound to an open destructive
/// confirmation modal. Any change revokes the modal so a stale confirmation
/// can never execute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConfirmContext {
    pub account: model::SteamId,
    pub active_download: Option<model::AppId>,
    pub playing: Option<model::AppId>,
    pub power_availability: Option<Availability>,
}

impl ConfirmContext {
    #[cfg(test)]
    pub(crate) fn for_action(
        action: DestructiveAction,
        state: &client::State,
        power: &PowerStatus,
    ) -> Self {
        Self {
            account: state.steam_id,
            active_download: active_download_id(state),
            playing: state.playing,
            power_availability: action
                .power_action()
                .and_then(|kind| power.confirm_availability(kind)),
        }
    }
}

/// Portable safety guard for destructive confirmation modals (Sleep, Restart,
/// Power off, Exit Aurora, Sign out).
///
/// Invariants:
/// - Always opens with focus on [`ConfirmFocus::Cancel`].
/// - Requires at least one reviewed frame before confirmation is armed.
/// - Immediately invalidates and forces focus back to `Cancel` if a new active
///   download starts, the active download/account/running game changes, or the
///   underlying power capability ceases to be available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConfirmModal {
    action: DestructiveAction,
    focus: ConfirmFocus,
    reviewed: Option<ConfirmContext>,
    invalidated: bool,
}

impl ConfirmModal {
    /// Open a destructive confirmation modal. Focus ALWAYS defaults to Cancel.
    pub(crate) fn open(action: DestructiveAction) -> Self {
        Self {
            action,
            focus: ConfirmFocus::Cancel,
            reviewed: None,
            invalidated: false,
        }
    }

    /// Open a modal only when the action is honestly available in `status`.
    /// System power actions that are blocked, loading, in flight, or
    /// indeterminate return `None` instead of presenting a fake prompt.
    #[cfg(test)]
    pub(crate) fn open_for_status(action: DestructiveAction, status: &PowerStatus) -> Option<Self> {
        if let Some(power_action) = action.power_action() {
            let avail = status.confirm_availability(power_action)?;
            if !avail.is_available() {
                return None;
            }
        }
        Some(Self::open(action))
    }

    #[cfg(test)]
    pub(crate) const fn action(&self) -> DestructiveAction {
        self.action
    }

    #[cfg(test)]
    pub(crate) const fn focus(&self) -> ConfirmFocus {
        self.focus
    }

    pub(crate) const fn is_invalidated(&self) -> bool {
        self.invalidated
    }

    /// Move focus inside the modal; once invalidated, focus remains on Cancel.
    pub(crate) fn set_focus(&mut self, focus: ConfirmFocus) {
        // Do not save a confirm intent that arrived on the opening frame.
        self.focus = if self.invalidated || self.reviewed.is_none() {
            ConfirmFocus::Cancel
        } else {
            focus
        };
    }

    /// Cancel or blur the modal: revokes review state and restores Cancel focus.
    pub(crate) fn cancel(&mut self) {
        self.focus = ConfirmFocus::Cancel;
        self.reviewed = None;
        self.invalidated = true;
    }

    /// Validate the live context against the modal.
    ///
    /// Returns `true` only once the same valid context has been reviewed across
    /// frames. If a new active download starts (or download, account, running
    /// game, or power availability changes), the modal is invalidated
    /// immediately and focus is forced back to `Cancel`.
    pub(crate) fn review(&mut self, context: ConfirmContext) -> bool {
        if self.invalidated {
            self.focus = ConfirmFocus::Cancel;
            return false;
        }
        if let Some(power_action) = self.action.power_action() {
            let honest = context
                .power_availability
                .map(|avail| effective_availability(power_action, avail));
            if !honest.is_some_and(Availability::is_available) {
                self.cancel();
                return false;
            }
        }
        if let Some(previous) = self.reviewed {
            if previous != context {
                self.cancel();
                return false;
            }
            true
        } else {
            self.reviewed = Some(context);
            false
        }
    }

    /// Attempt to confirm the destructive action under `context`. Succeeds only
    /// when reviewed, still valid, and explicitly focused on `Confirm`.
    pub(crate) fn try_confirm(&mut self, context: ConfirmContext) -> Option<DestructiveAction> {
        if !self.review(context) || self.focus != ConfirmFocus::Confirm {
            return None;
        }
        self.cancel();
        Some(self.action)
    }
}

fn availability_from_failure(action: PowerAction, failure: Failure) -> Availability {
    match failure {
        // A missing screen-lock property/method means this session cannot
        // lock, not that the whole device lacks the action.
        Failure::Blocked(Blocked::Unsupported) if action == PowerAction::Lock => {
            Availability::Blocked(Blocked::LockUnsupported)
        }
        Failure::Blocked(blocked) => Availability::Blocked(blocked),
        Failure::AuthorizationRequired | Failure::AuthorizationCancelled | Failure::NotAuthorized => {
            Availability::Blocked(Blocked::NotPermitted)
        }
        Failure::Failed | Failure::OutcomeUnknown => Availability::Blocked(Blocked::Unknown),
    }
}

enum Job {
    Probe { gate: u64, seq: u64 },
    Perform { action: PowerAction, gate: u64, review: Option<PowerReview> },
}

impl Job {
    fn gate(&self) -> u64 {
        match self {
            Self::Probe { gate, .. } | Self::Perform { gate, .. } => *gate,
        }
    }

    fn reject_review(&self, reason: PowerReviewRejection) {
        if let Self::Perform { review: Some(review), .. } = self {
            review.reject(reason);
        }
    }
}

enum JobResult {
    /// The sleep/disconnect generation changed before the request could run
    /// (or before its result could be published). Nothing is reported.
    Dropped,
    Probe {
        seq: u64,
        actions: [Availability; 4],
    },
    Perform {
        action: PowerAction,
        result: Result<(), Failure>,
        /// A fresh snapshot after a refusal, so the UI shows the new cause.
        refreshed: Option<[Availability; 4]>,
        /// True once `Bus::perform` was entered. If the generation changes
        /// after that point, the outcome is unknown rather than "not sent".
        attempted: bool,
    },
}

#[derive(Default)]
struct Gate {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    resume: Option<(crate::odin_resume::Input, crate::odin_resume::InputStamp)>,
    /// Test double for the sleep generation. Production uses the existing
    /// Odin resume monitor instead of a second listener.
    #[cfg(test)]
    paused: bool,
    /// Bumped only when the input generation actually changes during a
    /// user-initiated probe. A plain re-probe in the same generation does not
    /// invalidate an in-flight action; a wake/sleep/monitor-loss does, and a
    /// job confirmed in an older generation can never pass the gate again.
    generation: u64,
}

impl Gate {
    /// Start accepting work for the generation that is current now. Called
    /// only for a user-initiated probe, which cannot come from a stale frame.
    fn refresh(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((input, stamp)) = &mut self.resume {
            let current = input.stamp();
            if current != *stamp {
                *stamp = current;
                self.generation = self.generation.wrapping_add(1);
            }
        }
    }

    fn allowed(&self) -> bool {
        #[cfg(test)]
        if self.paused {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((input, stamp)) = &self.resume {
            return input.accepts(*stamp);
        }
        true
    }
}

struct State {
    shutdown: bool,
    /// Set when the worker could not be started or the runtime/bus client
    /// could not be created, so a later probe cannot wait forever.
    unavailable: bool,
    queued: VecDeque<Job>,
    published: PowerStatus,
    /// Origin of the most recent admitted perform, only for readout attribution.
    /// Ordinary policy actions have no scoped review and replace this witness.
    published_review: Option<PowerReview>,
    /// Incremented per probe request. Only the newest generation may publish.
    probe_seq: u64,
    probe_done: u64,
    capability_generation: u64,
    review_scope: Option<Arc<PowerReviewScope>>,
    // A confirmed wake may arrive before the worker publishes its Suspend
    // reply. Remember that edge so a late timeout cannot recreate a sleep lock.
    confirmed_wakes: u64,
    gate: Gate,
    pre_sleep_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            shutdown: false,
            unavailable: false,
            queued: VecDeque::new(),
            published: PowerStatus::default(),
            published_review: None,
            probe_seq: 0,
            probe_done: 0,
            capability_generation: 0,
            review_scope: None,
            confirmed_wakes: 0,
            gate: Gate::default(),
            pre_sleep_hook: None,
        }
    }
}

impl State {
    fn loading(&self) -> bool {
        self.probe_done < self.probe_seq
    }

    fn review_current(&self, review: &PowerReview) -> bool {
        !self.shutdown
            && !self.unavailable
            && !self.loading()
            && self.published.indeterminate.is_none()
            && self.gate.allowed()
            && self.gate.generation == review.gate_generation
            && self.capability_generation == review.capability_generation
            && self.review_scope.as_ref().is_some_and(|scope| Arc::ptr_eq(scope, &review.scope))
    }

    fn cancel_queued_reviews(&self, reason: PowerReviewRejection) {
        for job in &self.queued {
            job.reject_review(reason);
        }
    }

    /// Cancel work that belongs to a generation invalidated by sleep. A
    /// request that already reached the bus is not repeated; its result is
    /// simply not shown.
    fn drop_stale(&mut self) {
        self.cancel_queued_reviews(PowerReviewRejection::StaleReview);
        self.published_review = None;
        self.queued.clear();
        self.published.in_flight = None;
        self.published.loading = false;
        // Cancel pending probes without rewinding completed snapshots.
        self.probe_seq = self.probe_done;
        // Old capabilities/outcome must not be presented as current after a
        // sleep/disconnect. Keep an unknown outcome: it is a safety block, not
        // stale optimistic data.
        if self.published.indeterminate.is_none() {
            self.published.capabilities = None;
            self.published.outcome = None;
        }
    }
}

type Shared = Arc<(Mutex<State>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Owns the worker thread and the latest published state. Methods take
/// `&self`: the UI reads a snapshot each frame, and while `loading` or
/// `in_flight` is set it asks egui to repaint so the result appears without
/// any background UI access.
pub(crate) struct PowerMonitor {
    shared: Shared,
    /// Serializes inspection, reaping and replacement of the single worker.
    /// Never join a live worker: power attempts may legitimately await a reply.
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set only by the test constructor; permits a fake bus on non-Linux hosts.
    injected: bool,
    #[cfg(test)]
    spawn_override: Option<Box<dyn Fn(Shared) -> std::io::Result<std::thread::JoinHandle<()>> + Send + Sync>>,
}

impl Default for PowerMonitor {
    fn default() -> Self {
        Self {
            shared: Shared::default(),
            handle: Mutex::new(None),
            injected: false,
            #[cfg(test)]
            spawn_override: None,
        }
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared);
            state.shutdown = true;
            state.cancel_queued_reviews(PowerReviewRejection::Revoked);
            state.queued.clear();
            self.shared.1.notify_all();
        }
        let handle = self.handle.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(handle) = handle {
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl PowerMonitor {
    fn enabled(&self) -> bool {
        self.injected || cfg!(target_os = "linux")
    }

    /// One launch path for production and inert test factories. Construction
    /// failure and panics publish the same terminal unavailable state.
    fn spawn_worker(&self) -> std::io::Result<std::thread::JoinHandle<()>> {
        #[cfg(test)]
        if let Some(spawn) = &self.spawn_override {
            return spawn(Arc::clone(&self.shared));
        }
        if !self.injected {
            #[cfg(target_os = "linux")]
            {
                return spawn_power_worker(Arc::clone(&self.shared), "bp-system-power", live::LiveBus::new);
            }
        }
        Err(std::io::Error::other("power worker unavailable"))
    }

    /// Only explicit page entry may replace a failed worker. A generic
    /// refresh (including policy and stale-confirmation paths) must not
    /// accidentally recover and arm another power action.
    fn probe_impl(&self, recover_on_open: bool, allow_initial: bool) {
        if !self.enabled() {
            return;
        }
        let mut handle = self.handle.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if handle.as_ref().is_some_and(|worker| !worker.is_finished()) {
            let mut state = lock(&self.shared);
            if !state.shutdown && !state.unavailable {
                self.queue_probe(&mut state);
            }
            return;
        }
        if handle.is_some() {
            if !recover_on_open {
                return;
            }
            // is_finished() was observed while holding the lifecycle lock;
            // join cannot wait on bus I/O. No old worker can publish afterward.
            if let Some(finished) = handle.take() {
                let _ = finished.join();
            }
            mark_unavailable(Arc::clone(&self.shared));
        }
        {
            let mut state = lock(&self.shared);
            if state.shutdown || (!recover_on_open && (state.unavailable || !allow_initial)) {
                return;
            }
            // No worker and no queued action: failures retire all previous
            // work and invalidate reviews. Keep an unknown outcome forever
            // unless the existing verified wake/reconciliation settles it.
            state.unavailable = false;
            state.published.capabilities = None;
            self.queue_probe(&mut state);
        }
        match self.spawn_worker() {
            Ok(worker) => *handle = Some(worker),
            Err(_) => mark_unavailable(Arc::clone(&self.shared)),
        }
    }

    /// A read-only snapshot for the menu. No bus work happens here.
    pub(crate) fn snapshot(&self) -> PowerStatus {
        self.snapshot_for_review(None).0
    }

    /// Match the current published request under the same lock as its status.
    /// This does not renew a ticket or confer authority to perform an action.
    pub(crate) fn snapshot_for_review(&self, review: Option<&PowerReview>) -> (PowerStatus, bool) {
        let state = lock(&self.shared);
        let mut status = state.published.clone();
        status.supported = self.enabled();
        status.loading = state.loading();
        // If a sleep/wake transition invalidated the current generation while
        // the worker was idle, hide stale pre-sleep capabilities/outcomes so
        // the UI prompts a fresh probe and revokes any open confirmation.
        if !state.gate.allowed() && status.indeterminate.is_none() {
            status.capabilities = None;
            status.outcome = None;
        }
        let same_request = review.is_some_and(|review| {
            state.published_review.as_ref() == Some(review)
                && state.review_scope.as_ref().is_some_and(|scope| Arc::ptr_eq(scope, &review.scope))
                && state.gate.generation == review.gate_generation
                && state.gate.allowed()
        });
        (status, same_request)
    }

    /// Ordinary read-only refresh. May start a never-used monitor, but
    /// never replaces a worker after a failed thread/runtime/write.
    pub(crate) fn probe(&self) {
        self.probe_impl(false, true);
    }

    /// Explicit System Power page entry. Only this path may re-open after
    /// startup failure or a worker that has actually terminated.
    pub(crate) fn probe_on_open(&self) {
        self.probe_impl(true, true);
    }

    fn queue_probe(&self, state: &mut State) {
        state.gate.refresh();
        state.capability_generation = state.capability_generation.wrapping_add(1);
        state.probe_seq = state.probe_seq.wrapping_add(1);
        let seq = state.probe_seq;
        let gate = state.gate.generation;
        state.published.loading = true;
        if state.published.indeterminate.is_none() {
            state.published.outcome = None;
            if state.published.in_flight.is_none() {
                state.published_review = None;
            }
        }
        // A newer probe replaces any older one that has not started yet.
        state.queued.retain(|job| !matches!(job, Job::Probe { .. }));
        state.queued.push_back(Job::Probe { gate, seq });
        self.shared.1.notify_one();
    }

    /// Publish on session changes even without a rendered menu, and publish
    /// None when disconnected or the exact active instance cannot be proven.
    /// A transition away and back does not revalidate the prior ticket.
    pub(crate) fn publish_review_scope(&self, scope: Option<PowerReviewScope>) {
        let mut state = lock(&self.shared);
        if state.review_scope.as_deref() != scope.as_ref() {
            state.review_scope = scope.map(Arc::new);
            state.published_review = None;
        }
    }

    /// Capture at review, not at destructive activation.
    pub(crate) fn review_power(&self, action: PowerAction) -> Option<PowerReview> {
        if !self.enabled() {
            return None;
        }
        let state = lock(&self.shared);
        let availability = Self::dispatch_availability(&state, action).ok()?;
        Some(PowerReview {
            action,
            scope: Arc::clone(state.review_scope.as_ref()?),
            capability_generation: state.capability_generation,
            gate_generation: state.gate.generation,
            availability,
            stage: Arc::new(Mutex::new(ReviewStage::Open)),
        })
    }

    pub(crate) fn review_is_current(&self, review: &PowerReview) -> bool {
        let state = lock(&self.shared);
        state.review_current(review)
            && Self::dispatch_availability(&state, review.action) == Ok(review.availability)
            && *review.stage() == ReviewStage::Open
    }

    /// Ok means enqueued, not sent or accepted by the bus.
    pub(crate) fn perform_scoped(&self, action: PowerAction, review: PowerReview) -> Result<(), PowerReviewRejection> {
        if !self.enabled() {
            return Err(PowerReviewRejection::Unavailable);
        }
        let mut state = lock(&self.shared);
        {
            let mut stage = review.stage();
            match *stage {
                ReviewStage::Open => {}
                ReviewStage::Rejected(reason) => return Err(reason),
                _ => return Err(PowerReviewRejection::AlreadySubmitted),
            }
            let outcome = if action != review.action || !state.review_current(&review) {
                Err(PowerReviewRejection::StaleReview)
            } else {
                Self::dispatch_availability(&state, action).and_then(|availability| {
                    if availability == review.availability { Ok(()) } else { Err(PowerReviewRejection::StaleReview) }
                })
            };
            if let Err(reason) = outcome {
                *stage = ReviewStage::Rejected(reason);
                return Err(reason);
            }
            *stage = ReviewStage::Queued;
        }
        self.enqueue_perform(&mut state, action, Some(review));
        Ok(())
    }

    /// Legacy non-menu actions retain their existing policy; the confirmed
    /// menu uses the scoped entry point above.
    /// Queue one action. Returns `false` when the action is not
    /// currently available, the snapshot is loading, or another action is in
    /// flight, so the caller cannot bypass the capability query or confirm.
    pub(crate) fn perform(&self, action: PowerAction) -> bool {
        if !self.enabled() {
            return false;
        }
        let mut state = lock(&self.shared);
        if Self::dispatch_availability(&state, action).is_err() {
            return false;
        }
        self.enqueue_perform(&mut state, action, None);
        true
    }

    fn dispatch_availability(state: &State, action: PowerAction) -> Result<Availability, PowerReviewRejection> {
        if state.shutdown || state.unavailable
            || state.published.in_flight.is_some() || state.published.indeterminate.is_some()
            || state.loading() || !state.gate.allowed()
        {
            return Err(PowerReviewRejection::Unavailable);
        }
        if action == PowerAction::Lock {
            return Err(PowerReviewRejection::Blocked(Blocked::LockHandlerMissing));
        }
        let capabilities = state.published.capabilities.ok_or(PowerReviewRejection::Unavailable)?;
        let availability = effective_availability(action, capabilities.actions[action.index()]);
        match availability {
            Availability::Blocked(blocked) => Err(PowerReviewRejection::Blocked(blocked)),
            _ => Ok(availability),
        }
    }

    fn enqueue_perform(&self, state: &mut State, action: PowerAction, review: Option<PowerReview>) {
        let gate = state.gate.generation;
        state.published.in_flight = Some(action);
        state.published.outcome = None;
        state.published_review = review.clone();
        state.queued.push_back(Job::Perform { action, gate, review });
        self.shared.1.notify_one();
    }

    pub(crate) fn clear_outcome(&self) {
        let mut state = lock(&self.shared);
        state.published.outcome = None;
        state.published_review = None;
    }

    /// Called only for a confirmed resume, never just a monitor reconnect or
    /// a fresh menu probe. Refresh an already-used menu without replaying any
    /// action: physical event0 short presses are owned by armada-powerbuttond,
    /// and odin_resume supplies the trusted logind wake, not a second key reader.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn on_wake_confirmed(&self) {
        let mut state = lock(&self.shared);
        state.confirmed_wakes = state.confirmed_wakes.wrapping_add(1);
        state.published_review = None;
        // Revoke *all* queued confirmations even if a coalesced prepare/resume
        // notification supplied no new monitor stamp. Only a new probe can arm one.
        state.gate.generation = state.gate.generation.wrapping_add(1);
        if state.published.indeterminate == Some(PowerAction::Sleep) {
            state.published.indeterminate = None;
        }
        // A previously visible menu must not retain pre-suspend capabilities, even
        // when a hardware button (rather than our Sleep action) initiated the cycle.
        // Preserve an uncertain restart/shutdown and never clear a worker-owned write.
        // A failed worker stays explicitly unavailable, rather than
        // prompting an automatic recovery from an ordinary refresh.
        if !state.unavailable {
            state.published.capabilities = None;
        }
        if state.published.indeterminate.is_none() {
            state.published.outcome = None;
        }
        drop(state);
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        super::armada_power::invalidate_tuning_on_wake();
        // Refresh only a live worker; resume is not an explicit page entry.
        self.probe_impl(false, false);
    }

    /// Bind the existing Odin sleep monitor. A prepare/lost notification
    /// invalidates queued and in-flight results; the next user probe refreshes
    /// the generation after wake.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn bind_resume(&self, input: crate::odin_resume::Input) {
        let mut state = lock(&self.shared);
        let current = input.stamp();
        if state.gate.resume.as_ref().is_some_and(|(_, old)| *old != current) {
            state.gate.generation = state.gate.generation.wrapping_add(1);
        }
        state.gate.resume = Some((input.clone(), current));
    }

    /// Register a callback invoked immediately before `PowerAction::Sleep`
    /// reaches `logind` so Aurora drops its own keep-alive block inhibitor first.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn set_pre_sleep_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.shared).pre_sleep_hook = Some(hook);
    }

    #[cfg(test)]
    fn with_bus(bus: impl Bus + Send + 'static) -> Self {
        let mut monitor = Self::default();
        monitor.injected = true;
        let handle = spawn_power_worker(Arc::clone(&monitor.shared), "bp-system-power-test", move || Some(bus))
            .expect("spawn test power worker");
        *monitor.handle.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
        monitor
    }

    #[cfg(test)]
    fn with_worker_factory(
        spawn: impl Fn(Shared) -> std::io::Result<std::thread::JoinHandle<()>> + Send + Sync + 'static,
    ) -> Self {
        let mut monitor = Self::default();
        monitor.injected = true;
        monitor.spawn_override = Some(Box::new(spawn));
        monitor
    }

    #[cfg(test)]
    fn set_paused(&self, paused: bool) {
        let mut state = lock(&self.shared);
        if state.gate.paused != paused {
            state.gate.paused = paused;
            if paused {
                state.gate.generation = state.gate.generation.wrapping_add(1);
            }
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn spawn_power_worker<B: Bus + 'static>(
    shared: Shared,
    name: &str,
    make_bus: impl FnOnce() -> Option<B> + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let crash_shared = Arc::clone(&shared);
    std::thread::Builder::new().name(name.into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match make_bus() {
                Some(bus) => run(shared, bus),
                None => mark_unavailable(shared),
            }
        }));
        if result.is_err() {
            // A panic must not leave loading forever or suggest a successful write.
            mark_unavailable(crash_shared);
        }
    })
}

fn mark_unavailable(shared: Shared) {
    let mut state = lock(&shared);
    state.unavailable = true;
    state.published_review = None;
    state.capability_generation = state.capability_generation.wrapping_add(1);
    state.cancel_queued_reviews(PowerReviewRejection::Unavailable);
    state.queued.clear();
    if let Some(action) = state.published.in_flight.take() {
        if state.published.indeterminate.is_none() {
            // A worker panic during a write may have sent the request.
            state.published.indeterminate = Some(action);
            state.published.outcome = Some(Outcome::Unknown(action));
        }
    }
    state.published.loading = false;
    state.published.capabilities =
        Some(Capabilities { actions: normalized_actions([Availability::Blocked(Blocked::LoginUnavailable); 4]) });
    state.probe_seq = state.probe_done;
}

/// Drop one job that belongs to an older input generation. Work queued behind
/// it (for example a fresh probe) is left in place; stale capabilities are
/// cleared so the UI cannot present pre-sleep state as current.
fn clear_stale_job(state: &mut State, job: Job) {
    job.reject_review(PowerReviewRejection::StaleReview);
    match job {
        Job::Perform { action, review, .. } => {
            state.published_review = None;
            if state.published.in_flight == Some(action) {
                state.published.in_flight = None;
            }
            if state.published.indeterminate.is_none() {
                state.published.capabilities = None;
                state.published.outcome = review
                    .and_then(|review| review.rejection())
                    .map(|_| Outcome::Failed(action, Failure::AuthorizationCancelled));
            }
        }
        Job::Probe { seq, .. } => {
            if state.probe_seq == seq {
                state.probe_done = seq;
                state.published.capabilities = None;
            }
            state.published.loading = state.loading();
        }
    }
}

fn run(shared: Shared, mut bus: impl Bus) {
    loop {
        let (job, wakes_at_dispatch) = {
            let mut state = lock(&shared);
            loop {
                if state.shutdown {
                    return;
                }
                if state.queued.is_empty() {
                    state = shared.1.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                if !state.gate.allowed() {
                    state.drop_stale();
                    state = shared.1.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                let Some(job) = state.queued.pop_front() else {
                    continue;
                };
                if job.gate() != state.gate.generation {
                    clear_stale_job(&mut state, job);
                    continue;
                }
                break (job, state.confirmed_wakes);
            }
        };
        let is_sleep = matches!(&job, Job::Perform { action: PowerAction::Sleep, .. });
        let pre_sleep_hook = if is_sleep {
            lock(&shared).pre_sleep_hook.clone()
        } else {
            None
        };
        let gate = Arc::clone(&shared);
        let allowed = move |generation: u64| {
            let state = gate.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.gate.generation == generation
                && state.gate.allowed()
                && (!is_sleep || state.confirmed_wakes == wakes_at_dispatch)
        };
        let authorize = |generation, review: Option<&PowerReview>, claim| {
            let state = lock(&shared);
            let system_current = !state.shutdown
                && state.gate.generation == generation
                && state.gate.allowed()
                && (!is_sleep || state.confirmed_wakes == wakes_at_dispatch);
            let Some(review) = review else { return system_current; };
            let mut stage = review.stage();
            if *stage != ReviewStage::Queued {
                return false;
            }
            if !system_current || !state.review_current(review) {
                *stage = ReviewStage::Rejected(PowerReviewRejection::StaleReview);
                return false;
            }
            // This is the one-shot dispatch decision under the same lock as
            // scope publication. Never hold the UI lock across bus I/O.
            if claim {
                *stage = ReviewStage::Dispatched;
            }
            true
        };
        let result = execute(&mut bus, &job, &allowed, &authorize, pre_sleep_hook.as_deref());
        let mut state = lock(&shared);
        if state.shutdown {
            return;
        }
        let stale = job.gate() != state.gate.generation || !state.gate.allowed();
        let woke_during_sleep = is_sleep && state.confirmed_wakes != wakes_at_dispatch;
        if stale || woke_during_sleep {
            if let JobResult::Perform { action, result, attempted: true, .. } = result {
                // PrepareForSleep(true) normally invalidates the stamp before
                // Suspend returns. An accepted Sleep is not indeterminate. A
                // confirmed wake also settles a late, possibly timed-out Sleep.
                if is_sleep && (result.is_ok() || woke_during_sleep) {
                    clear_stale_job(&mut state, job);
                    continue;
                }
                // A different attempted write may still complete. Preserve the
                // existing permanent safety block for restart and shutdown.
                state.published.in_flight = None;
                if state.published.indeterminate.is_none() {
                    state.published.indeterminate = Some(action);
                    state.published.outcome = Some(Outcome::Unknown(action));
                }
                state.published.loading = state.loading();
            } else if state.gate.allowed() {
                clear_stale_job(&mut state, job);
            } else {
                job.reject_review(PowerReviewRejection::StaleReview);
                state.drop_stale();
            }
            continue;
        }
        apply(&mut state, result);
    }
}

fn query(bus: &mut impl Bus, still_current: impl Fn() -> bool) -> Option<[Availability; 4]> {
    let mut actions = [Availability::Blocked(Blocked::LoginUnavailable); 4];
    for (index, action) in ACTIONS.iter().enumerate() {
        // A sleep boundary invalidates the whole snapshot. Stop between bounded bus
        // reads rather than delaying the first fresh post-wake probe behind stale I/O.
        if !still_current() { return None; }
        actions[index] = bus.availability(*action);
    }
    still_current().then_some(actions)
}

/// Check authoritative scope and system generation both around preflight and
/// at the adapter's actual write boundary. A refused review never sends a write.
fn execute(
    bus: &mut impl Bus,
    job: &Job,
    allowed: &dyn Fn(u64) -> bool,
    authorize: &(dyn Fn(u64, Option<&PowerReview>, bool) -> bool + Sync),
    pre_sleep_hook: Option<&(dyn Fn() + Send + Sync)>,
) -> JobResult {
    match job {
        Job::Probe { gate, seq } => {
            let Some(actions) = query(bus, || allowed(*gate)) else {
                return JobResult::Dropped;
            };
            JobResult::Probe { seq: *seq, actions: normalized_actions(actions) }
        }
        Job::Perform { action, gate, review } => {
            let (action, gate, review) = (*action, *gate, review.as_ref());
            let cancelled = || {
                let Some(review) = review else { return JobResult::Dropped; };
                review.reject(PowerReviewRejection::StaleReview);
                JobResult::Perform {
                    action,
                    result: Err(Failure::AuthorizationCancelled),
                    refreshed: None,
                    attempted: false,
                }
            };
            if !authorize(gate, review, false) {
                return cancelled();
            }
            let availability = effective_availability(action, bus.availability(action));
            if !authorize(gate, review, false) {
                return cancelled();
            }
            if let Availability::Blocked(blocked) = availability {
                if let Some(review) = review {
                    review.reject(PowerReviewRejection::Blocked(blocked));
                }
                let refreshed = query(bus, || allowed(gate)).map(normalized_actions);
                return JobResult::Perform {
                    action,
                    result: Err(Failure::Blocked(blocked)),
                    refreshed,
                    attempted: false,
                };
            }
            if let Some(review) = review && review.availability != availability {
                review.reject(PowerReviewRejection::StaleReview);
                return JobResult::Perform {
                    action,
                    result: Err(Failure::AuthorizationCancelled),
                    refreshed: query(bus, || allowed(gate)).map(normalized_actions),
                    attempted: false,
                };
            }
            // Preserve the keep-alive until a still-current, permitted sleep.
            if action == PowerAction::Sleep && let Some(hook) = pre_sleep_hook {
                hook();
            }
            if !authorize(gate, review, false) {
                return cancelled();
            }
            // The same send adapter serves spawned async readback and the
            // power worker. Keep its borrowed gate Sync, including the
            // one-shot attempt marker; authorization is still live at send.
            let attempted = AtomicBool::new(false);
            let before_send = || {
                if attempted.load(Ordering::Acquire) || !authorize(gate, review, true) {
                    return false;
                }
                attempted.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            };
            let result = bus.perform_checked(action, &before_send);
            if !attempted.load(Ordering::Acquire) {
                if result == Err(Failure::AuthorizationCancelled) {
                    return cancelled();
                }
                if let Some(review) = review {
                    review.reject(match result {
                        Err(Failure::Blocked(blocked)) => PowerReviewRejection::Blocked(blocked),
                        _ => PowerReviewRejection::Unavailable,
                    });
                }
            }
            // No optimistic success if an adapter returned without a send claim.
            let result = if !attempted.load(Ordering::Acquire) && result.is_ok() { Err(Failure::Failed) } else { result };
            let refreshed = match result {
                // A pre-send cancellation and unconfirmed writes do not
                // trigger work. Keep the old refresh for actual bus refusals.
                Ok(()) | Err(Failure::OutcomeUnknown) => None,
                Err(Failure::AuthorizationCancelled) if !attempted.load(Ordering::Acquire) => None,
                Err(_) => query(bus, || allowed(gate)).map(normalized_actions),
            };
            JobResult::Perform { action, result, refreshed, attempted: attempted.load(Ordering::Acquire) }
        }
    }
}

fn apply(state: &mut State, result: JobResult) {
    match result {
        JobResult::Dropped => {}
        JobResult::Probe { seq, actions } => {
            if seq == state.probe_seq {
                state.probe_done = seq;
                state.published.capabilities = Some(Capabilities { actions });
            }
            // If a newer probe is queued, keep `loading` true until it lands.
            state.published.loading = state.loading();
        }
        JobResult::Perform { action, result, refreshed, attempted: _ } => {
            if let Some(actions) = refreshed {
                state.capability_generation = state.capability_generation.wrapping_add(1);
                state.published.capabilities = Some(Capabilities { actions });
            }
            if state.published.in_flight == Some(action) {
                state.published.in_flight = None;
            }
            state.published.outcome = Some(match result {
                Ok(()) => Outcome::Accepted(action),
                Err(Failure::OutcomeUnknown) => {
                    state.published.indeterminate = Some(action);
                    Outcome::Unknown(action)
                }
                Err(failure) => Outcome::Failed(action, failure),
            });
            state.published.loading = state.loading();
        }
    }
}

/// A value-only view of the existing host battery observation. It cannot read a
/// device, change charge policy, or renew the producer's timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderBatteryKind {
    Absent,
    Legacy,
    Unknown,
    Discharging,
    Low,
    Charging,
    Full,
    Stopped,
    External,
    Fault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeaderBatteryDisplay {
    pub(crate) kind: HeaderBatteryKind,
    pub(crate) percent: Option<u8>,
    pub(crate) external: bool,
    pub(crate) critical: bool,
    pub(crate) charge_limit: Option<u8>,
    pub(crate) power_source: Option<bool>,
}

impl HeaderBatteryDisplay {
    pub(crate) fn visible(self) -> bool {
        self.kind != HeaderBatteryKind::Absent
    }

    pub(crate) fn green(self) -> bool {
        self.external && matches!(self.kind, HeaderBatteryKind::Charging | HeaderBatteryKind::Full | HeaderBatteryKind::Legacy)
    }

    /// Match the measured fill's low-level color. A confirmed charging/full
    /// mark supersedes low ink, while a fault keeps its independent warning.
    pub(crate) fn low_level(self) -> bool {
        self.kind == HeaderBatteryKind::Low || (!self.green()
            && self.kind != HeaderBatteryKind::Fault && self.percent.is_some_and(|pct| pct <= 20))
    }

    /// Keep an observed stop separate from both Full and an applied limit.
    /// No same-pack threshold is part of this worker publication.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn from_observation(
        percent: Option<u8>, direction: Option<bool>, stopped: bool, full: bool,
        ac: Option<bool>, low: bool, fault: bool,
    ) -> Self {
        use HeaderBatteryKind::*;
        let percent = percent.filter(|&pct| pct <= 100);
        let external = ac == Some(true);
        let kind = match (direction, stopped, full, ac) {
            _ if fault => Fault,
            (Some(true), false, false, Some(true)) => Charging,
            (None, false, true, _) => Full,
            (None, true, false, _) => Stopped,
            (Some(false), false, false, _) if low || percent.is_some_and(|pct| pct <= 20) => Low,
            (Some(false) | None, false, false, Some(true)) => External,
            (Some(false), false, false, _) => Discharging,
            (None, false, false, _) if low => Low,
            _ => Unknown,
        };
        let critical = kind == Low && direction == Some(false)
            && percent.is_some_and(|pct| pct <= 5);
        Self { kind, percent, external, critical, charge_limit: None, power_source: ac }
    }

    /// Threshold, phase and input source must be the same worker receipt.
    /// Stopped at the threshold is not proof of charge protection.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn from_active_charge(
        percent: Option<u8>, low: bool, fault: bool,
        readback: super::armada_power::ActiveChargeReadback,
    ) -> Self {
        use super::hardware_info::BatteryStatus;
        let direction = match readback.status {
            BatteryStatus::Charging => Some(true),
            BatteryStatus::Discharging => Some(false),
            _ => None,
        };
        let mut display = Self::from_observation(
            percent, direction, readback.status == BatteryStatus::NotCharging,
            readback.status == BatteryStatus::Full, readback.ac, low, fault,
        );
        if readback.status == BatteryStatus::Charging && readback.ac.is_none() && !fault {
            // Explicit kernel phase, unknown input: no green charging bolt.
            display.kind = HeaderBatteryKind::Charging;
        }
        display.charge_limit = Some(readback.threshold_pct);
        display
    }
}

/// Passive battery presentation for one UI frame. Both the header and the
/// Settings rows use this exact owned value; writer capability stays separate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BatteryUiSnapshot {
    pub(crate) display: HeaderBatteryDisplay,
    pub(crate) detail: String,
    pub(crate) phase: super::hardware_info::BatteryStatus,
    pub(crate) worker_ticket: Option<(std::time::Instant, u64)>,
}

impl BatteryUiSnapshot {
    pub(crate) fn sampled_at(&self) -> Option<std::time::Instant> {
        self.worker_ticket.map(|(sampled_at, _)| sampled_at)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn from_worker(
        battery: super::telemetry::Battery, pack: Option<super::telemetry::QamBatteryReadback>,
    ) -> Self {
        use super::hardware_info::BatteryStatus as Phase;
        use super::telemetry::{Battery, Charge};
        use HeaderBatteryKind::*;
        let Some(pack) = pack else {
            let kind = if battery == Battery::Absent { Absent } else { Unknown };
            return Self {
                display: HeaderBatteryDisplay { kind, percent: None, external: false,
                    critical: false, charge_limit: None, power_source: None },
                detail: if kind == Absent { Battery::Absent } else { Battery::Unknown }
                    .ui_detail(None, None),
                phase: Phase::Unknown,
                worker_ticket: None,
            };
        };
        // The same selected internal pack owns all passive fields. A separate
        // threshold read is corroboration only, never a newer phase/AC source.
        let mut display = HeaderBatteryDisplay::from_observation(
            pack.percent, pack.direction, pack.stopped, pack.full, pack.ac, pack.low, pack.fault);
        if !pack.fault && pack.direction == Some(true) && !pack.stopped && !pack.full && pack.ac.is_none() {
            // Explicit pack phase, unknown external input: no green fill.
            display.kind = Charging;
        }
        let phase = match display.kind {
            Charging => Phase::Charging,
            Full => Phase::Full,
            Stopped => Phase::NotCharging,
            Discharging | Low | External if pack.direction == Some(false) => Phase::Discharging,
            _ => Phase::Unknown,
        };
        display.charge_limit = pack.active_charge
            .filter(|receipt| receipt.status == phase && receipt.ac == pack.ac)
            .map(|receipt| receipt.threshold_pct);
        let charge = match phase {
            Phase::Charging => Charge::Charging, Phase::Full => Charge::Full,
            Phase::NotCharging => Charge::Stopped, Phase::Discharging => Charge::Discharging,
            _ => Charge::Unknown,
        };
        let detail = battery.ui_detail(Some(charge), Some(display.low_level()));
        Self { display, detail, phase, worker_ticket: Some(pack.ticket) }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn legacy(status: &super::SystemStatus) -> Self {
        use HeaderBatteryKind::*;
        let percent = status.battery_percent.filter(|&pct| pct <= 100);
        Self {
            display: HeaderBatteryDisplay {
                kind: if percent.is_some() { Legacy } else { Absent },
                percent, external: percent.is_some() && status.battery_charging,
                critical: false, charge_limit: None, power_source: None,
            },
            detail: percent.map(|pct| format!("{pct}%")).unwrap_or_default(),
            phase: super::hardware_info::BatteryStatus::Unknown,
            worker_ticket: None,
        }
    }
}

#[derive(Clone)]
struct FrameBatterySnapshot {
    frame: u64,
    wake: u64,
    value: BatteryUiSnapshot,
}

fn frame_battery_with(
    ctx: &egui::Context, wake: u64, sample: impl FnOnce() -> BatteryUiSnapshot,
) -> BatteryUiSnapshot {
    let frame = ctx.cumulative_frame_nr();
    let id = egui::Id::unique("ui-internal-battery-snapshot").with(ctx.viewport_id());
    if let Some(old) = ctx.data(|d| d.get_temp::<FrameBatterySnapshot>(id))
        && old.frame == frame && old.wake == wake
    { return old.value; }
    let value = sample();
    ctx.data_mut(|d| d.insert_temp(id, FrameBatterySnapshot { frame, wake, value: value.clone() }));
    value
}

pub(crate) fn frame_battery_snapshot(ctx: &egui::Context, status: &super::SystemStatus) -> BatteryUiSnapshot {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    let wake = crate::odin_resume::recovery::global_wake_epoch();
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    let wake = 0;
    frame_battery_with(ctx, wake, || {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let _ = status; // a percent-equal stale health cache is not identity.
            use super::telemetry::Battery;
            let Some((battery, pack, remaining)) = super::SystemStatus::latest_ui_battery_readback() else {
                return BatteryUiSnapshot::from_worker(Battery::Unknown, None);
            };
            ctx.request_repaint_after(remaining);
            BatteryUiSnapshot::from_worker(battery, pack)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { BatteryUiSnapshot::legacy(status) }
    })
}

#[cfg(test)]
pub(crate) fn header_battery_display(status: &super::SystemStatus) -> HeaderBatteryDisplay {
    frame_battery_snapshot(&egui::Context::default(), status).display
}

#[cfg(test)]
#[test]
fn w52_m26a_battery_render_reads_once_per_frame_and_retires_on_wake() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let make = |pct, charging| BatteryUiSnapshot {
        display: HeaderBatteryDisplay::from_observation(Some(pct), Some(charging),
            false, false, Some(charging), false, false),
        detail: format!("{pct}%"), phase: super::hardware_info::BatteryStatus::Unknown,
        worker_ticket: None,
    };
    let charging = make(18, true);
    let draining = make(18, false);
    let mut first = ctx.run_ui(egui::RawInput::default(), |ui| {
        let a = frame_battery_with(ui.ctx(), 10, || charging.clone());
        assert_eq!(a, charging);
        let b = frame_battery_with(ui.ctx(), 10, || panic!("second read in same frame"));
        assert_eq!(b, charging);
        assert!(b.display.green() && !b.display.low_level());
        let c = frame_battery_with(ui.ctx(), 11, || draining.clone());
        assert_eq!(c, draining);
        assert!(c.display.low_level() && !c.display.green());
        assert_eq!(frame_battery_with(ui.ctx(), 11, || panic!("second read after wake")), draining);
    });
    textures.finish(&mut first);
    let mut next = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert_eq!(frame_battery_with(ui.ctx(), 11, || charging.clone()), charging);
        assert_eq!(
            frame_battery_with(ui.ctx(), 11, || panic!("second read in next frame")),
            charging,
        );
    });
    textures.finish(&mut next);
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn m48a_battery_ui_drops_missing_pack_and_restores_same_level_from_new_source() {
    use super::hardware_info::BatteryStatus as Phase;
    use super::telemetry::{Battery, Charge, Details, QamBatteryReadback};
    use HeaderBatteryKind as Kind;
    use std::time::{Duration, Instant};

    let ctx = egui::Context::default();
    let start = Instant::now();
    let present = |elapsed, wake, ac| {
        let charge = if ac { Charge::Charging } else { Charge::Discharging };
        BatteryUiSnapshot::from_worker(
            Battery::Present {
                percent: Some(17),
                charge,
                details: Details::default(),
            },
            Some(QamBatteryReadback {
                ticket: (start + Duration::from_secs(elapsed), wake),
                percent: Some(17),
                direction: Some(ac),
                full: false,
                stopped: false,
                low: false,
                fault: false,
                seconds: None,
                power_mw: None,
                ac_input_mw: None,
                ac: Some(ac),
                temp_tenths_c: None,
                active_charge: None,
            }),
        )
    };
    let charging = present(0, 41, true);
    let discharging = present(2, 41, false);
    let after_wake = present(3, 42, true);
    // This is the exact fallback used when the original worker ticket is
    // missing, contended, expired, or no longer belongs to the current wake.
    let missing = BatteryUiSnapshot::from_worker(Battery::Unknown, None);
    let absent = BatteryUiSnapshot::from_worker(Battery::Absent, None);

    assert_eq!(charging.display.kind, Kind::Charging);
    assert!(charging.display.green());
    assert!(!charging.display.low_level());
    assert_eq!(discharging.display.kind, Kind::Low);
    assert!(!discharging.display.green());
    assert!(discharging.display.low_level());
    assert_eq!(discharging.phase, Phase::Discharging);
    assert_eq!(charging.display.percent, discharging.display.percent);
    assert_ne!(charging.detail, discharging.detail);
    assert_eq!(missing.display.kind, Kind::Unknown);
    assert!(missing.display.visible());
    assert_eq!(missing.display.percent, None);
    assert_eq!(missing.display.power_source, None);
    assert_eq!(missing.display.charge_limit, None);
    assert_eq!(missing.phase, Phase::Unknown);
    assert_eq!(missing.worker_ticket, None);
    assert_eq!(absent.display.kind, Kind::Absent);
    assert!(!absent.display.visible());
    assert_ne!(missing.detail, absent.detail);

    for (expected, wake, check_wake_cut) in [
        (&charging, 41, false),
        (&missing, 41, false),
        (&discharging, 41, true),
        (&after_wake, 42, false),
    ] {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let reading = frame_battery_with(ui.ctx(), wake, || expected.clone());
            assert_eq!(&reading, expected);
            // Both consumers share the first observation, even if the worker
            // changes its publication between the two reads in this frame.
            assert_eq!(
                frame_battery_with(ui.ctx(), wake, || panic!("read twice in one frame")),
                reading,
            );
            if check_wake_cut {
                assert_eq!(
                    frame_battery_with(ui.ctx(), 42, || missing.clone()),
                    missing,
                );
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }
    assert_eq!(after_wake.worker_ticket, Some((start + Duration::from_secs(3), 42)));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn m48r_same_level_charge_readback_stays_with_the_observed_cable_and_phase() {
    use super::armada_power::ActiveChargeReadback;
    use super::hardware_info::BatteryStatus as Phase;
    use super::telemetry::{Battery, Charge, Details, QamBatteryReadback};
    use HeaderBatteryKind as Kind;
    use std::time::{Duration, Instant};

    let ctx = egui::Context::default();
    let start = Instant::now();
    let old_ac_receipt = ActiveChargeReadback {
        threshold_pct: 80, status: Phase::NotCharging, ac: Some(true),
    };
    let after_replug = ActiveChargeReadback {
        threshold_pct: 75, status: Phase::NotCharging, ac: Some(true),
    };
    let cases = [
        // Measured pack level and limit agree. Neither the equality nor a
        // stopped phase means the battery is Full or the writer succeeded.
        (Some(true), Charge::Stopped, Some(old_ac_receipt), Kind::Stopped, None, Some(80)),
        // Same level AND phase; only the source contradicts the old receipt.
        (Some(false), Charge::Stopped, Some(old_ac_receipt), Kind::Stopped, None, None),
        // Same AC again but a different phase. The old stop cannot apply.
        (Some(true), Charge::Charging, Some(old_ac_receipt), Kind::Charging, Some(true), None),
        // A new genuine readback can disagree with the measured pack level.
        (Some(true), Charge::Stopped, Some(after_replug), Kind::Stopped, None, Some(75)),
        // If the next read fails, don't substitute capacity or the last result.
        (Some(true), Charge::Stopped, None, Kind::Stopped, None, None),
    ];
    for (i, (ac, charge, active_charge, kind, direction, limit)) in cases.into_iter().enumerate() {
        let ticket = (start + Duration::from_millis(i as u64), 7);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let pack = QamBatteryReadback {
                ticket,
                percent: Some(80),
                direction,
                full: false,
                stopped: charge == Charge::Stopped,
                low: false,
                fault: false,
                seconds: None,
                power_mw: None,
                ac_input_mw: None,
                ac,
                temp_tenths_c: None,
                active_charge,
            };
            let snapshot = frame_battery_with(ui.ctx(), 7, || BatteryUiSnapshot::from_worker(
                Battery::Present { percent: Some(80), charge, details: Details::default() },
                Some(pack),
            ));
            let phase = if charge == Charge::Stopped { Phase::NotCharging } else { Phase::Charging };
            assert_eq!((snapshot.worker_ticket, snapshot.phase), (Some(ticket), phase));
            assert_eq!((snapshot.display.kind, snapshot.display.percent), (kind, Some(80)));
            assert_eq!((snapshot.display.power_source, snapshot.display.charge_limit), (ac, limit));
            assert_eq!(snapshot.display.green(), charge == Charge::Charging);
            assert!(snapshot.detail.contains("80%"));
            assert_eq!(
                frame_battery_with(ui.ctx(), 7, || panic!("second consumer must use this frame's observation")),
                snapshot,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }
}

#[cfg(test)]
#[test]
fn w52_m24r_header_measured_limit_never_infers_protection() {
    use super::armada_power::ActiveChargeReadback;
    use super::hardware_info::BatteryStatus::*;
    let make = |status, ac| HeaderBatteryDisplay::from_active_charge(Some(80), false, false,
        ActiveChargeReadback { threshold_pct: 80, status, ac });
    let stopped = make(NotCharging, Some(true));
    assert_eq!(stopped.kind, HeaderBatteryKind::Stopped);
    assert_eq!(stopped.charge_limit, Some(80));
    assert_eq!(stopped.power_source, Some(true));
    assert!(!stopped.green());
    assert_eq!(make(Charging, Some(true)).kind, HeaderBatteryKind::Charging);
    assert!(make(Charging, Some(true)).green());
    assert_eq!(make(Charging, None).kind, HeaderBatteryKind::Charging);
    assert!(!make(Charging, None).green());
    assert_eq!(make(NotCharging, Some(false)).power_source, Some(false));
    assert_eq!(make(Unknown, None).kind, HeaderBatteryKind::Unknown);
}

#[cfg(test)]
#[test]
fn w52_header_battery_projection_does_not_confuse_limit_power_and_charge() {
    use HeaderBatteryKind::*;
    let seen = HeaderBatteryDisplay::from_observation;
    let samples = [
        (Some(8), Some(false), false, false, Some(false), false, false, Low, false),
        (None, Some(false), false, false, Some(false), true, false, Low, false),
        (Some(80), Some(true), false, false, Some(true), false, false, Charging, true),
        (Some(80), Some(true), false, false, Some(false), false, false, Unknown, false),
        (Some(80), Some(true), false, false, None, false, false, Unknown, false),
        (None, None, false, false, None, false, false, Unknown, false),
        (Some(80), None, true, false, Some(true), false, false, Stopped, false),
        (Some(80), None, true, false, Some(false), false, false, Stopped, false),
        (Some(80), None, false, false, Some(true), false, false, External, false),
        (Some(80), Some(false), false, false, Some(true), false, false, External, false),
        (Some(100), None, false, true, Some(true), false, false, Full, true),
        (Some(100), None, false, true, Some(false), false, false, Full, false),
        (Some(100), None, true, true, Some(true), false, false, Unknown, false),
        (Some(55), Some(true), false, false, Some(true), false, true, Fault, false),
        (Some(101), None, false, false, None, false, false, Unknown, false),
    ];
    for (pct, direction, stopped, full, ac, low, fault, kind, green) in samples {
        let actual = seen(pct, direction, stopped, full, ac, low, fault);
        assert_eq!(actual.kind, kind);
        assert_eq!(actual.green(), green);
        assert_eq!(actual.percent, pct.filter(|&v| v <= 100));
        assert_eq!(actual.external, ac == Some(true));
        assert_eq!(actual.critical, kind == Low && direction == Some(false) && pct.is_some_and(|v| v <= 5));
    }
}

/// Launcher display preference, not part of the measured battery state.
pub(crate) const BATTERY_TEXT_PREFERENCE: &str = "battery_percentage_display.json";
// Keep every top-bar read independent of the writer's disk lock. The
// unknown sentinel is distinct from a real saved false.
static BATTERY_TEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BATTERY_TEXT_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn battery_text_at(path: &std::path::Path) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    use std::io::{ErrorKind, Read};
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !meta.is_file() || meta.len() > 64 { return Err(ErrorKind::InvalidData.into()); }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() { return Err(ErrorKind::InvalidData.into()); }
    let mut bytes = Vec::new();
    file.take(65).read_to_end(&mut bytes)?;
    if bytes.len() > 64 { return Err(ErrorKind::InvalidData.into()); }
    let value = serde_json::from_slice(&bytes)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
    Ok(Some((bytes, value)))
}

fn publish_battery_text(observed: std::io::Result<Option<(Vec<u8>, bool)>>) -> bool {
    let value = match observed { Ok(Some((_, true))) => 2, Ok(_) => 1, Err(_) => 3 };
    use std::sync::atomic::Ordering::{Acquire, Release};
    // All publications hold BATTERY_TEXT_IO. Record changes, not merely
    // equality of booleans, so a changed-away-and-back edit cannot be replayed.
    let old = BATTERY_TEXT.load(Acquire);
    if old & 3 != value {
        BATTERY_TEXT.store((old & !3).wrapping_add(4) | value, Release);
    }
    value != 3
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BatteryPercentageSnapshot {
    pub(crate) value: bool,
    stamp: u64,
}

pub(crate) fn cached_battery_percentage() -> Option<BatteryPercentageSnapshot> {
    let stamp = BATTERY_TEXT.load(std::sync::atomic::Ordering::Acquire);
    match stamp & 3 {
        1 | 2 => Some(BatteryPercentageSnapshot { value: stamp & 3 == 2, stamp }),
        _ => None,
    }
}

pub(crate) fn show_battery_percentage() -> bool {
    #[cfg(not(test))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static INITIALIZING: AtomicBool = AtomicBool::new(false);
        if BATTERY_TEXT.load(Ordering::Acquire) == 0
            && INITIALIZING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            && std::thread::Builder::new().name("aurora-battery-display".into()).spawn(|| {
                // Do not let a slow config read (including first launch)
                // hold up the Steam top bar or any other settings frame.
                refresh_battery_percentage();
                INITIALIZING.store(false, Ordering::Release);
            }).is_err()
        {
            INITIALIZING.store(false, Ordering::Release);
        }
    }
    cached_battery_percentage().is_some_and(|snapshot| snapshot.value)
}

pub(crate) fn refresh_battery_percentage() -> bool {
    let Ok(_guard) = BATTERY_TEXT_IO.lock() else { return false; };
    publish_battery_text(battery_text_at(&client::store::config_dir().join(BATTERY_TEXT_PREFERENCE)))
}

pub(crate) fn edit_battery_percentage(before: BatteryPercentageSnapshot, current: impl Fn() -> bool) -> bool {
    let Ok(_guard) = BATTERY_TEXT_IO.lock() else { return false; };
    if !current() || cached_battery_percentage() != Some(before) { return false; }
    let path = client::store::config_dir().join(BATTERY_TEXT_PREFERENCE);
    let result: std::io::Result<_> = (|| {
        let raw = battery_text_at(&path)?;
        let latest = raw.as_ref().is_some_and(|(_, value)| *value);
        if latest != before.value || battery_text_at(&path)? != raw || !current() {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let value = if before.value { "false" } else { "true" };
        super::display_ergonomics::save_json_atomic_private(&path, value)?;
        let readback = battery_text_at(&path)?;
        if !readback.as_ref().is_some_and(|(bytes, _)| bytes == value.as_bytes()) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(readback)
    })();
    match result {
        Ok(observed) => publish_battery_text(Ok(observed)),
        Err(_) => {
            publish_battery_text(battery_text_at(&path));
            false
        }
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use futures_util::StreamExt;
    use serde::Serialize;
    use std::num::NonZeroU32;
    use std::time::Duration;
    use tokio::runtime::Runtime;
    use zbus::{
        Connection, Message, MessageStream,
        connection::Builder as ConnectionBuilder,
        message::{Flags, Type},
        names::OwnedUniqueName,
        zvariant::{DynamicType, OwnedObjectPath, OwnedValue},
    };

    const BUS: &str = "org.freedesktop.DBus";
    const BUS_PATH: &str = "/org/freedesktop/DBus";
    const LOGIN: &str = "org.freedesktop.login1";
    const LOGIN_PATH: &str = "/org/freedesktop/login1";
    const MANAGER: &str = "org.freedesktop.login1.Manager";
    const SESSION: &str = "org.freedesktop.login1.Session";
    const PROPS: &str = "org.freedesktop.DBus.Properties";
    const SOCKET: &str = "unix:path=/run/dbus/system_bus_socket";
    // One stage of open(); the outer CONNECT_BUDGET bounds the whole open so a
    // hung bus cannot consume the probe/write budget. Each read below is also
    // bounded by its caller (PROBE_LIMIT) instead of running unbounded.
    const CONNECT_LIMIT: Duration = Duration::from_secs(4);
    const CONNECT_BUDGET: Duration = Duration::from_secs(6);
    // Includes connection setup and the capability read. The previous code
    // could spend up to ~64s across four actions because open() was outside
    // this budget; a hung bus is now bounded per action.
    const PROBE_LIMIT: Duration = Duration::from_secs(8);
    const SEND_LIMIT: Duration = Duration::from_secs(4);
    // Interactive authorization may legitimately wait for a human. We do not
    // turn a 60s timeout into "not executed": a write that was sent and then
    // times out/disconnects becomes OutcomeUnknown, which blocks retries.
    const WRITE_WAIT_LIMIT: Duration = Duration::from_secs(5 * 60);

    /// The real logind client. It connects only to the fixed system bus
    /// socket with EXTERNAL auth, resolves and verifies logind's unique owner
    /// (UID 0, valid PID), and then addresses only that unique name. A missing
    /// logind is never auto-started by a query. The connection is dropped on
    /// transport failures and re-established for the next request.
    pub(super) struct LiveBus {
        runtime: Runtime,
        link: Option<(Connection, OwnedUniqueName)>,
    }

    /// A sent call and the stream that must deliver its verified reply. The
    /// stream is created before sending so a fast reply cannot be missed.
    struct Sent {
        serial: NonZeroU32,
        stream: MessageStream,
    }

    impl LiveBus {
        pub(super) fn new() -> Option<Self> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            Some(Self { runtime, link: None })
        }
    }

    impl Bus for LiveBus {
        fn availability(&mut self, action: PowerAction) -> Availability {
            let mut link = self.link.take();
            let result = self.runtime.block_on(async {
                within(PROBE_LIMIT, async {
                    // Connection setup is inside the same probe budget now.
                    let (connection, owner) = ensure_link(&mut link, CONNECT_BUDGET).await?;
                    query_action(&connection, owner.as_str(), action).await
                })
                .await
            });
            self.link = link;
            match result {
                Ok(availability) => availability,
                Err(failure) => {
                    if matches!(failure, Failure::Blocked(Blocked::LoginUnavailable | Blocked::Timeout)) {
                        self.link = None;
                    }
                    availability_from_failure(action, failure)
                }
            }
        }

        fn perform(&mut self, action: PowerAction) -> Result<(), Failure> {
            self.perform_checked(action, &|| true)
        }

        fn perform_checked(&mut self, action: PowerAction, before_send: &(dyn Fn() -> bool + Sync)) -> Result<(), Failure> {
            let mut link = self.link.take();
            let result = self.runtime.block_on(async {
                // Connection setup is bounded and happens before any write; a
                // failure here is definitely "not sent".
                let (connection, owner) = ensure_link(&mut link, CONNECT_BUDGET).await?;
                perform_action(&connection, owner.as_str(), action, before_send).await
            });
            self.link = link;
            if matches!(
                result,
                Err(Failure::Blocked(Blocked::LoginUnavailable | Blocked::Timeout)) | Err(Failure::OutcomeUnknown)
            ) {
                self.link = None;
            }
            result
        }
    }

    async fn ensure_link(
        link: &mut Option<(Connection, OwnedUniqueName)>,
        limit: Duration,
    ) -> Result<(Connection, OwnedUniqueName), Failure> {
        if let Some(link) = link {
            return Ok(link.clone());
        }
        let opened = within(limit, open()).await?;
        *link = Some(opened.clone());
        Ok(opened)
    }

    async fn within<T>(
        limit: Duration,
        future: impl std::future::Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        match tokio::time::timeout(limit, future).await {
            Ok(result) => result,
            Err(_) => Err(Failure::Blocked(Blocked::Timeout)),
        }
    }

    fn classify(error: zbus::Error) -> Failure {
        match error {
            zbus::Error::MethodError(name, detail, _) => classify_error_name(name.as_str(), detail.as_deref()),
            zbus::Error::InputOutput(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                Failure::Blocked(Blocked::Timeout)
            }
            zbus::Error::InputOutput(_)
            | zbus::Error::Handshake(_)
            | zbus::Error::Address(_)
            | zbus::Error::InvalidReply
            | zbus::Error::MissingField
            | zbus::Error::MissingParameter(_) => Failure::Blocked(Blocked::LoginUnavailable),
            zbus::Error::Unsupported | zbus::Error::InterfaceNotFound => {
                Failure::Blocked(Blocked::Unsupported)
            }
            _ => Failure::Failed,
        }
    }

    fn reply_meta<'a>(header: &'a zbus::message::Header<'a>, message_type: Type) -> ReplyMeta<'a> {
        ReplyMeta {
            serial: header.reply_serial().map(NonZeroU32::get),
            sender: header.sender().map(|sender| sender.as_str()),
            kind: match message_type {
                Type::MethodReturn => ReplyKind::MethodReturn,
                Type::Error => ReplyKind::Error,
                _ => ReplyKind::Other,
            },
        }
    }

    fn build_message<B>(
        connection: &Connection,
        destination: &str,
        path: &str,
        interface: &str,
        method: &str,
        flags: Option<Flags>,
        body: &B,
    ) -> Result<Message, Failure>
    where
        B: Serialize + DynamicType,
    {
        let mut builder = Message::method_call(path, method)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?;
        if let Some(sender) = connection.unique_name() {
            builder = builder.sender(sender).map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?;
        }
        builder = builder
            .destination(destination)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?;
        builder = builder
            .interface(interface)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?;
        if let Some(flag) = flags {
            builder = builder.with_flags(flag).map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?;
        }
        builder.build(body).map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
    }

    /// Send one message through our own reply filter. For a write, an error or
    /// timeout *after* the send attempt is OutcomeUnknown: the request may have
    /// reached logind and may still be waiting for polkit authorization.
    async fn send_message(connection: &Connection, message: Message, write: bool) -> Result<Sent, Failure> {
        send_message_checked(connection, message, write, &|| true).await
    }

    async fn send_message_checked(
        connection: &Connection, message: Message, write: bool, before_send: &(dyn Fn() -> bool + Sync),
    ) -> Result<Sent, Failure> {
        let serial = message.primary_header().serial_num();
        // The unfiltered receiver is activated before sending so no reply can
        // race the stream setup. We do not use zbus's method-return receiver:
        // it matches reply_serial only and does not verify the sender.
        let stream = MessageStream::from(connection);
        if !before_send() {
            return Err(Failure::AuthorizationCancelled);
        }
        match tokio::time::timeout(SEND_LIMIT, connection.send(&message)).await {
            Ok(Ok(())) => Ok(Sent { serial, stream }),
            Ok(Err(error)) => Err(if write { Failure::OutcomeUnknown } else { classify(error) }),
            Err(_) => Err(if write { Failure::OutcomeUnknown } else { Failure::Blocked(Blocked::Timeout) }),
        }
    }

    /// Wait for the reply to `sent`, trusting only a message whose reply serial
    /// and sender both match. Forged/incorrect replies are ignored and never
    /// return success or failure. A parent timeout (`within`) may cancel us.
    async fn await_reply(sent: Sent, expected_sender: &str, write: bool) -> Result<Message, Failure> {
        let Sent { serial, mut stream } = sent;
        while let Some(item) = stream.next().await {
            let reply = match item {
                Ok(reply) => reply,
                Err(error) => {
                    return Err(if write { Failure::OutcomeUnknown } else { classify(error) });
                }
            };
            let header = reply.header();
            if reply_verdict(expected_sender, serial.get(), &reply_meta(&header, reply.message_type())) == ReplyVerdict::Ignore {
                continue;
            }
            if reply.message_type() == Type::Error {
                // A verified error reply from the owner is a definite refusal;
                // the action was not performed by logind.
                return Err(classify(zbus::Error::from(reply)));
            }
            return Ok(reply);
        }
        Err(if write { Failure::OutcomeUnknown } else { Failure::Blocked(Blocked::LoginUnavailable) })
    }

    async fn call_verified<B>(
        connection: &Connection,
        destination: &str,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<Message, Failure>
    where
        B: Serialize + DynamicType,
    {
        let message = build_message(connection, destination, path, interface, method, None, body)?;
        let sent = send_message(connection, message, false).await?;
        await_reply(sent, destination, false).await
    }

    async fn bus_call(connection: &Connection, method: &str, argument: &str) -> Result<Message, Failure> {
        call_verified(connection, BUS, BUS_PATH, BUS, method, &argument).await
    }

    async fn open() -> Result<(Connection, OwnedUniqueName), Failure> {
        let builder = ConnectionBuilder::address(SOCKET)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?
            .auth_mechanism(zbus::AuthMechanism::External);
        let connection = within(CONNECT_LIMIT, async {
            builder.build().await.map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;

        let owner: OwnedUniqueName = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetNameOwner", LOGIN).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if !owner.as_str().starts_with(':') {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        let uid: u32 = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetConnectionUnixUser", owner.as_str()).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if uid != 0 {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        let pid: u32 = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetConnectionUnixProcessID", owner.as_str()).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        Ok((connection, owner))
    }

    async fn query_action(connection: &Connection, owner: &str, action: PowerAction) -> Result<Availability, Failure> {
        match action {
            PowerAction::Lock => {
                // CanLock only proves the session class has a lock concept.
                // This build has no verified handler that would actually lock
                // the screen, so effective_availability() always turns a
                // would-be ready Lock into Blocked(LockHandlerMissing).
                let can_lock = lock_availability(connection, owner, std::process::id()).await?;
                Ok(effective_availability(PowerAction::Lock, can_lock))
            }
            PowerAction::Sleep => {
                let raw = can(connection, owner, "CanSuspend").await?;
                let avail = capability_from_str(&raw);
                if avail == Availability::Blocked(Blocked::Inhibited) {
                    if let Ok(inhibitors) = list_inhibitors(connection, owner).await {
                        return Ok(resolve_suspend_inhibitor_availability(
                            &raw,
                            &inhibitors,
                            std::process::id(),
                        ));
                    }
                }
                Ok(avail)
            }
            PowerAction::Restart => can(connection, owner, "CanReboot").await.map(|value| capability_from_str(&value)),
            PowerAction::ShutDown => can(connection, owner, "CanPowerOff").await.map(|value| capability_from_str(&value)),
        }
    }

    async fn perform_action(
        connection: &Connection, owner: &str, action: PowerAction, before_send: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), Failure> {
        match action {
            // Defense in depth: do not send Session.Lock without a verified
            // handler. The menu never offers it, and the portable PowerMonitor
            // also refuses it before reaching this point.
            PowerAction::Lock => Err(Failure::Blocked(Blocked::LockHandlerMissing)),
            PowerAction::Sleep => {
                // Flush neutral controller state before asking logind to suspend so no
                // held button or stick axis stays latched if freeze races UI quiesce.
                client::pads::flush_neutral_for_sleep();
                interactive_power(connection, owner, "Suspend", before_send).await
            }
            PowerAction::Restart => interactive_power(connection, owner, "Reboot", before_send).await,
            PowerAction::ShutDown => interactive_power(connection, owner, "PowerOff", before_send).await,
        }
    }

    async fn can(connection: &Connection, owner: &str, method: &str) -> Result<String, Failure> {
        let reply = call_verified(connection, owner, LOGIN_PATH, MANAGER, method, &()).await?;
        reply.body().deserialize().map_err(|_| Failure::Failed)
    }

    async fn list_inhibitors(
        connection: &Connection,
        owner: &str,
    ) -> Result<Vec<InhibitorEntry>, Failure> {
        let reply =
            call_verified(connection, owner, LOGIN_PATH, MANAGER, "ListInhibitors", &()).await?;
        let raw: Vec<(String, String, String, String, u32, u32)> =
            reply.body().deserialize().map_err(|_| Failure::Failed)?;
        Ok(raw
            .into_iter()
            .map(|(what, who, why, mode, uid, pid)| InhibitorEntry {
                what,
                who,
                why,
                mode,
                uid,
                pid,
            })
            .collect())
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn read_settings_power_source() -> Option<IdlePowerSource> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;

        // Fixed firmware field used by Odin telemetry. Do not infer AC from
        // a full/stopped battery or a missing value. Never access DPMS here.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open("/run/vpower/ac_status")
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 64 {
            return None;
        }
        let mut raw = String::new();
        file.take(65).read_to_string(&mut raw).ok()?;
        (raw.len() <= 64).then(|| parse_idle_power_source(&raw)).flatten()
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) async fn read_settings_idle_lock() -> Result<IdleLockScope, Failure> {
        within(Duration::from_secs(2), async {
            let (connection, owner) = open().await?;
            let inhibitors = list_inhibitors(&connection, owner.as_str()).await?;
            Ok(read_own_idle_lock_scope(&inhibitors, std::process::id(), unsafe {
                libc::geteuid()
            }))
        }).await
    }

    async fn get_session(connection: &Connection, owner: &str, pid: u32) -> Result<OwnedObjectPath, Failure> {
        let reply = call_verified(connection, owner, LOGIN_PATH, MANAGER, "GetSessionByPID", &(pid,)).await?;
        reply.body().deserialize().map_err(|_| Failure::Failed)
    }

    async fn discussion_session_flags(connection: &Connection, owner: &str, session: &str)
        -> Result<[bool; 3], Failure> {
        let mut values = [false; 3];
        for (i, property) in ["Active", "Remote", "LockedHint"].into_iter().enumerate() {
            let reply = call_verified(connection, owner, session, PROPS, "Get", &(SESSION, property)).await?;
            let value: OwnedValue = reply.body().deserialize().map_err(|_| Failure::Failed)?;
            values[i] = bool::try_from(value).map_err(|_| Failure::Failed)?;
        }
        Ok(values)
    }

    /// Existing verified no-auto-start login1 source, read-only. The exact
    /// process session and unique logind owner must survive the observation.
    /// Read each required boolean twice; absence, mismatch or wrong types
    /// cannot be treated as an unlocked local foreground session.
    pub(super) async fn read_discussion_local_session() -> Result<super::DiscussionLocalSession, Failure> {
        within(Duration::from_millis(1800), async {
            let (connection, owner) = open().await?;
            let pid = std::process::id();
            let session = get_session(&connection, owner.as_str(), pid).await?;
            let first = discussion_session_flags(&connection, owner.as_str(), session.as_str()).await?;
            let second = discussion_session_flags(&connection, owner.as_str(), session.as_str()).await?;
            let again = get_session(&connection, owner.as_str(), pid).await?;
            let current_owner: OwnedUniqueName = bus_call(&connection, "GetNameOwner", LOGIN).await?
                .body().deserialize().map_err(|_| Failure::Failed)?;
            if first != second || again != session || current_owner != owner {
                return Err(Failure::Blocked(Blocked::LoginUnavailable));
            }
            Ok(super::DiscussionLocalSession { owner: owner.as_str().to_owned(),
                session: session.as_str().to_owned(), active: first[0], remote: first[1], locked: first[2] })
        }).await
    }

    async fn lock_availability(connection: &Connection, owner: &str, pid: u32) -> Result<Availability, Failure> {
        let session = get_session(connection, owner, pid).await?;
        let reply =
            call_verified(connection, owner, session.as_str(), PROPS, "Get", &(SESSION, "CanLock")).await?;
        let value: OwnedValue = reply.body().deserialize().map_err(|_| Failure::Failed)?;
        let can_lock = bool::try_from(value).map_err(|_| Failure::Failed)?;
        Ok(if can_lock {
            Availability::Ready
        } else {
            Availability::Blocked(Blocked::LockUnsupported)
        })
    }

    async fn interactive_power(
        connection: &Connection, owner: &str, method: &str, before_send: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), Failure> {
        // interactive=true plus AllowInteractiveAuth lets polkit ask through
        // its normal agent. No inhibitor-ignore flags and no bypass.
        let message = build_message(
            connection,
            owner,
            LOGIN_PATH,
            MANAGER,
            method,
            Some(Flags::AllowInteractiveAuth),
            &(true,),
        )?;
        let sent = send_message_checked(connection, message, true, before_send).await?;
        let reply = match tokio::time::timeout(WRITE_WAIT_LIMIT, await_reply(sent, owner, true)).await {
            Ok(result) => result?,
            Err(_) => return Err(Failure::OutcomeUnknown),
        };
        // A verified MethodReturn means the method completed; a malformed body
        // still leaves the final outcome uncertain, so never report success.
        reply.body().deserialize::<()>().map_err(|_| Failure::OutcomeUnknown)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    struct FakeInner {
        actions: [Availability; 4],
        result: Result<(), Failure>,
        availability_calls: usize,
        perform_calls: usize,
        started: Option<Sender<()>>,
        release: Option<Receiver<()>>,
        availability_started: Option<Sender<()>>,
        availability_release: Option<Receiver<()>>,
        send_started: Option<Sender<()>>,
        send_release: Option<Receiver<()>>,
        panic_on_perform: bool,
    }

    impl Default for FakeInner {
        fn default() -> Self {
            Self {
                actions: [Availability::Blocked(Blocked::LoginUnavailable); 4],
                result: Ok(()),
                availability_calls: 0,
                perform_calls: 0,
                started: None,
                release: None,
                availability_started: None,
                availability_release: None,
                send_started: None,
                send_release: None,
                panic_on_perform: false,
            }
        }
    }

    #[derive(Clone, Default)]
    struct Fake {
        inner: Arc<Mutex<FakeInner>>,
    }

    impl Fake {
        fn ready() -> Self {
            Self::with([Availability::Ready; 4])
        }

        fn with(actions: [Availability; 4]) -> Self {
            let fake = Self::default();
            fake.inner.lock().unwrap().actions = actions;
            fake
        }

        fn inside<R>(&self, f: impl FnOnce(&mut FakeInner) -> R) -> R {
            f(&mut self.inner.lock().unwrap())
        }

        fn block_perform(&self) -> (Receiver<()>, Sender<()>) {
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            self.inside(|inner| {
                inner.started = Some(started_tx);
                inner.release = Some(release_rx);
            });
            (started_rx, release_tx)
        }

        fn block_send(&self) -> (Receiver<()>, Sender<()>) {
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            self.inside(|inner| {
                inner.send_started = Some(started_tx);
                inner.send_release = Some(release_rx);
            });
            (started_rx, release_tx)
        }

        fn block_availability(&self) -> (Receiver<()>, Sender<()>) {
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            self.inside(|inner| {
                inner.availability_started = Some(started_tx);
                inner.availability_release = Some(release_rx);
            });
            (started_rx, release_tx)
        }
    }

    impl Bus for Fake {
        fn availability(&mut self, action: PowerAction) -> Availability {
            let (started, release, result) = {
                let mut inner = self.inner.lock().unwrap();
                inner.availability_calls += 1;
                (inner.availability_started.take(), inner.availability_release.take(), inner.actions[action.index()])
            };
            if let Some(started) = started {
                let _ = started.send(());
            }
            if let Some(release) = release {
                let _ = release.recv();
            }
            result
        }

        fn perform_checked(&mut self, action: PowerAction, before_send: &(dyn Fn() -> bool + Sync)) -> Result<(), Failure> {
            let (started, release) = self.inside(|inner| (inner.send_started.take(), inner.send_release.take()));
            if let Some(started) = started {
                let _ = started.send(());
            }
            if let Some(release) = release {
                let _ = release.recv();
            }
            if !before_send() {
                return Err(Failure::AuthorizationCancelled);
            }
            self.perform(action)
        }

        fn perform(&mut self, _action: PowerAction) -> Result<(), Failure> {
            let (started, release, result, panic) = {
                let mut inner = self.inner.lock().unwrap();
                inner.perform_calls += 1;
                (inner.started.take(), inner.release.take(), inner.result, inner.panic_on_perform)
            };
            if panic {
                panic!("fake bus panic");
            }
            if let Some(started) = started {
                let _ = started.send(());
            }
            if let Some(release) = release {
                let _ = release.recv();
            }
            result
        }
    }

    fn wait_for(monitor: &PowerMonitor, what: &str, mut ready: impl FnMut(&PowerStatus) -> bool) -> PowerStatus {
        let start = Instant::now();
        loop {
            let status = monitor.snapshot();
            if ready(&status) {
                return status;
            }
            assert!(start.elapsed() < Duration::from_secs(3), "timed out waiting for {what}: {status:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn loaded(monitor: &PowerMonitor) -> PowerStatus {
        wait_for(monitor, "capabilities", |status| !status.loading && status.capabilities.is_some())
    }

    fn test_review_scope() -> PowerReviewScope {
        PowerReviewScope {
            account: 1,
            login_generation: 3,
            playing_revision: 7,
            playing_instance: Some((42, 11)),
            download_consent_version: 13,
            download_consent: DownloadConsent {
                worker: Some((51, 17)),
                rows: vec![(51, true, false, true)],
                queued: Vec::new(),
            },
        }
    }

    #[test]
    fn m6_final_send_gate_remains_live_and_claims_only_once() {
        #[derive(Default)]
        struct RecheckingBus { sends: usize }
        impl Bus for RecheckingBus {
            fn availability(&mut self, _: PowerAction) -> Availability { Availability::Ready }
            fn perform(&mut self, _: PowerAction) -> Result<(), Failure> {
                self.sends += 1;
                Ok(())
            }
            fn perform_checked(
                &mut self, action: PowerAction, before_send: &(dyn Fn() -> bool + Sync),
            ) -> Result<(), Failure> {
                if !before_send() {
                    return Err(Failure::AuthorizationCancelled);
                }
                assert!(!before_send(), "an adapter cannot re-claim the same attempt");
                self.perform(action)
            }
        }
        let mut bus = RecheckingBus::default();
        let job = Job::Perform { action: PowerAction::Restart, gate: 9, review: None };
        // Successful preflight does not authorize a later, refused claim.
        let result = execute(&mut bus, &job, &|_| true, &|_, _, claim| !claim, None);
        assert!(matches!(result, JobResult::Dropped));
        assert_eq!(bus.sends, 0);

        let claims = std::sync::atomic::AtomicUsize::new(0);
        let result = execute(&mut bus, &job, &|_| true, &|generation, _, claim| {
            if claim {
                claims.fetch_add(1, Ordering::Relaxed);
            }
            generation == 9
        }, None);
        assert!(matches!(result, JobResult::Perform { result: Ok(()), attempted: true, .. }));
        assert_eq!(claims.load(Ordering::Relaxed), 1);
        assert_eq!(bus.sends, 1);
    }

    #[test]
    fn m43c_readout_keeps_only_the_current_scoped_sleep_source() {
        let fake = Fake::ready();
        fake.inside(|inner| inner.result = Err(Failure::AuthorizationCancelled));
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.publish_review_scope(Some(test_review_scope()));
        monitor.probe();
        loaded(&monitor);
        let action = PowerAction::Sleep;
        let expected = Some(Outcome::Failed(action, Failure::AuthorizationCancelled));
        let scoped = monitor.review_power(action).unwrap();
        let unsubmitted = monitor.review_power(action).unwrap();
        let (started, release) = fake.block_perform();
        assert_eq!(monitor.perform_scoped(action, scoped.clone()), Ok(()));
        // Release the fake worker even if subsequent assertions fail.
        let received = started.recv_timeout(Duration::from_secs(3));
        let (pending, same) = monitor.snapshot_for_review(Some(&scoped));
        drop(release);
        received.unwrap();
        assert_eq!(pending.in_flight, Some(action));
        assert!(same);
        assert_eq!(wait_for(&monitor, "scoped failure", |p| p.outcome.is_some()).outcome, expected);
        assert!(monitor.snapshot_for_review(Some(&scoped)).1);
        assert!(!monitor.snapshot_for_review(Some(&unsubmitted)).1);

        // The independent policy can publish exactly the same action and failure
        // without a rendered frame between the two completed requests.
        assert!(monitor.perform(action));
        assert_eq!(wait_for(&monitor, "policy failure", |p| p.outcome.is_some()).outcome, expected);
        assert!(!monitor.snapshot_for_review(Some(&scoped)).1);

        let newer = monitor.review_power(action).unwrap();
        assert_eq!(monitor.perform_scoped(action, newer.clone()), Ok(()));
        assert_eq!(wait_for(&monitor, "new scoped failure", |p| p.outcome.is_some()).outcome, expected);
        assert!(!monitor.snapshot_for_review(Some(&scoped)).1);
        assert!(monitor.snapshot_for_review(Some(&newer)).1);
        monitor.on_wake_confirmed();
        assert!(!monitor.snapshot_for_review(Some(&newer)).1);
        assert_eq!(fake.inside(|inner| inner.perform_calls), 3);
    }

    #[test]
    fn w16_scoped_rejects_changed_context_after_confirmation_before_bus() {
        for change in 0..6 {
            let fake = Fake::ready();
            let monitor = PowerMonitor::with_bus(fake.clone());
            let original = test_review_scope();
            monitor.publish_review_scope(Some(original.clone()));
            monitor.probe();
            loaded(&monitor);
            let action = PowerAction::Restart;
            let review = monitor.review_power(action).unwrap();
            let (started, release) = fake.block_availability();
            assert_eq!(monitor.perform_scoped(action, review.clone()), Ok(()));
            started.recv_timeout(Duration::from_secs(3)).unwrap();

            let mut changed = original.clone();
            match change {
                // Same AppId, but a different launched process.
                0 => changed.playing_instance = Some((42, 12)),
                // Resume the same download with no change in its AppId.
                1 => changed.download_consent.rows[0].1 = false,
                2 => changed.account = 2,
                // Same-account sign-in and a new playing state are independent.
                3 => changed.login_generation += 1,
                4 => changed.playing_revision += 1,
                5 => changed.download_consent_version += 1,
                _ => unreachable!(),
            }
            monitor.publish_review_scope(Some(changed));
            // Even a return to equal values must not rearm the old ticket.
            monitor.publish_review_scope(Some(original));
            release.send(()).unwrap();
            let status = wait_for(&monitor, "stale ticket refused", |status| status.in_flight.is_none());
            assert_eq!(review.rejection(), Some(PowerReviewRejection::StaleReview));
            assert_eq!(status.outcome, Some(Outcome::Failed(action, Failure::AuthorizationCancelled)));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        }
    }

    #[test]
    fn w16_capability_refresh_or_explicit_revoke_stops_at_final_send_boundary() {
        for revoke in [false, true] {
            let fake = Fake::ready();
            let monitor = PowerMonitor::with_bus(fake.clone());
            monitor.publish_review_scope(Some(test_review_scope()));
            monitor.probe();
            loaded(&monitor);
            let action = PowerAction::ShutDown;
            let review = monitor.review_power(action).unwrap();
            let (started, release) = fake.block_send();
            assert_eq!(monitor.perform_scoped(action, review.clone()), Ok(()));
            started.recv_timeout(Duration::from_secs(3)).unwrap();
            let expected = if revoke {
                review.revoke();
                PowerReviewRejection::Revoked
            } else {
                // Even a refresh that ultimately returns Ready is a new epoch.
                monitor.probe();
                PowerReviewRejection::StaleReview
            };
            release.send(()).unwrap();
            let status = wait_for(&monitor, "send boundary cancelled", |status| status.in_flight.is_none());
            assert_eq!(review.rejection(), Some(expected));
            assert_eq!(status.outcome, Some(Outcome::Failed(action, Failure::AuthorizationCancelled)));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        }
    }

    #[test]
    fn w16_sleep_hook_cannot_bypass_a_system_gate_change() {
        let fake = Fake::ready();
        let monitor = Arc::new(PowerMonitor::with_bus(fake.clone()));
        let weak = Arc::downgrade(&monitor);
        monitor.set_pre_sleep_hook(Arc::new(move || weak.upgrade().unwrap().set_paused(true)));
        monitor.publish_review_scope(Some(test_review_scope()));
        monitor.probe();
        loaded(&monitor);
        let action = PowerAction::Sleep;
        let review = monitor.review_power(action).unwrap();
        assert_eq!(monitor.perform_scoped(action, review.clone()), Ok(()));
        wait_for(&monitor, "sleep gate refused", |status| status.in_flight.is_none());
        assert_eq!(review.rejection(), Some(PowerReviewRejection::StaleReview));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn w16_equal_scope_allows_one_send_and_duplicates_never_resend() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.publish_review_scope(Some(test_review_scope()));
        monitor.probe();
        loaded(&monitor);
        let action = PowerAction::Restart;
        let review = monitor.review_power(action).unwrap();
        monitor.publish_review_scope(Some(test_review_scope()));
        assert!(monitor.review_is_current(&review));
        let (started, release) = fake.block_perform();
        assert_eq!(monitor.perform_scoped(action, review.clone()), Ok(()));
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(monitor.perform_scoped(action, review.clone()), Err(PowerReviewRejection::AlreadySubmitted));
        release.send(()).unwrap();
        let status = wait_for(&monitor, "scoped send accepted", |status| status.in_flight.is_none());
        assert_eq!(status.outcome, Some(Outcome::Accepted(action)));
        assert_eq!(review.rejection(), None);
        assert_eq!(monitor.perform_scoped(action, review), Err(PowerReviewRejection::AlreadySubmitted));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn w16_scoped_system_denial_and_permission_change_do_not_send() {
        for (availability, reason) in [
            (Availability::Blocked(Blocked::Inhibited), PowerReviewRejection::Blocked(Blocked::Inhibited)),
            (Availability::Challenge, PowerReviewRejection::StaleReview),
        ] {
            let fake = Fake::ready();
            let monitor = PowerMonitor::with_bus(fake.clone());
            monitor.publish_review_scope(Some(test_review_scope()));
            monitor.probe();
            loaded(&monitor);
            let action = PowerAction::Restart;
            let review = monitor.review_power(action).unwrap();
            fake.inside(|inner| inner.actions[action.index()] = availability);
            assert_eq!(monitor.perform_scoped(action, review.clone()), Ok(()));
            wait_for(&monitor, "changed capability refused", |status| status.in_flight.is_none());
            assert_eq!(review.rejection(), Some(reason));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        }
    }

    #[test]
    fn stale_wake_probe_stops_after_current_read_without_action_or_partial_snapshot() {
        let mut fake = Fake::ready();
        let view = fake.clone();
        let allowed = || view.inside(|s| s.availability_calls == 0);
        assert_eq!(query(&mut fake, allowed), None);
        assert_eq!(view.inside(|s| (s.availability_calls, s.perform_calls)), (1, 0));
        assert_eq!(query(&mut fake, || true), Some([Availability::Ready; 4]));
        assert_eq!(view.inside(|s| (s.availability_calls, s.perform_calls)), (5, 0));
    }

    #[test]
    fn capability_strings_cover_logind_states() {
        assert_eq!(capability_from_str("yes"), Availability::Ready);
        assert_eq!(capability_from_str("challenge"), Availability::Challenge);
        assert_eq!(capability_from_str("no"), Availability::Blocked(Blocked::NotPermitted));
        assert_eq!(capability_from_str("na"), Availability::Blocked(Blocked::Unsupported));
        for inhibited in ["inhibited", "inhibitor-blocked", "challenge-inhibitor-blocked"] {
            assert_eq!(capability_from_str(inhibited), Availability::Blocked(Blocked::Inhibited), "{inhibited}");
        }
        // Unknown replies are never treated as permission.
        for unknown in ["", "maybe", "yes!"] {
            assert_eq!(capability_from_str(unknown), Availability::Blocked(Blocked::Unknown), "{unknown:?}");
        }
    }

    #[test]
    fn authorization_and_transport_errors_keep_their_cause() {
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.InteractiveAuthorizationRequired", None),
            Failure::AuthorizationRequired
        );
        assert_eq!(
            classify_error_name("org.freedesktop.PolicyKit1.Error.Cancelled", None),
            Failure::AuthorizationCancelled
        );
        assert_eq!(
            classify_error_name("org.freedesktop.PolicyKit1.Error.NotAuthorized", None),
            Failure::NotAuthorized
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.AccessDenied", Some("Operation not permitted")),
            Failure::NotAuthorized
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.AccessDenied", Some("Operation inhibited by a game")),
            Failure::Blocked(Blocked::Inhibited)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.login1.NoSuchSession", None),
            Failure::Blocked(Blocked::NoSession)
        );
        // GetSessionByPID returns NoSessionForPID, not NoSuchSession. Treat it
        // as the same user-visible cause so the NoSession path is reachable.
        assert_eq!(
            classify_error_name("org.freedesktop.login1.NoSessionForPID", None),
            Failure::Blocked(Blocked::NoSession)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.ServiceUnknown", None),
            Failure::Blocked(Blocked::LoginUnavailable)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.UnknownProperty", None),
            Failure::Blocked(Blocked::Unsupported)
        );
        // Older logind may describe a missing CanLock property in the detail.
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.Failed", Some("Unknown property CanLock")),
            Failure::Blocked(Blocked::Unsupported)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.NoReply", None),
            Failure::Blocked(Blocked::LoginUnavailable)
        );
        assert_eq!(classify_error_name("org.example.Other", Some("boom")), Failure::Failed);
    }

    #[test]
    fn forged_replies_are_never_trusted_as_success_or_failure() {
        let owner = ":1.42";
        let serial = 7;
        let forged_return = ReplyMeta { serial: Some(serial), sender: Some(":1.99"), kind: ReplyKind::MethodReturn };
        let forged_error = ReplyMeta { serial: Some(serial), sender: Some(":1.99"), kind: ReplyKind::Error };
        let owner_error = ReplyMeta { serial: Some(serial), sender: Some(owner), kind: ReplyKind::Error };
        let owner_return = ReplyMeta { serial: Some(serial), sender: Some(owner), kind: ReplyKind::MethodReturn };
        let wrong_serial = ReplyMeta { serial: Some(serial + 1), sender: Some(owner), kind: ReplyKind::MethodReturn };
        // A fake reply stream: first a forged success, then a real error.
        let mut replies = vec![forged_return, owner_error, owner_return];
        let accepted: Vec<_> = replies
            .drain(..)
            .filter(|reply| reply_verdict(owner, serial, reply) == ReplyVerdict::Accept)
            .collect();
        assert_eq!(accepted, vec![owner_error, owner_return]);
        // A forged success alone cannot produce a success; a forged error alone
        // cannot produce a failure; wrong serials are ignored as well.
        assert_eq!(reply_verdict(owner, serial, &forged_return), ReplyVerdict::Ignore);
        assert_eq!(reply_verdict(owner, serial, &forged_error), ReplyVerdict::Ignore);
        assert_eq!(reply_verdict(owner, serial, &wrong_serial), ReplyVerdict::Ignore);
        // Outside this set, only a matching owner error is accepted as an error.
        assert_eq!(reply_verdict(owner, serial, &owner_error), ReplyVerdict::Accept);
    }

    #[test]
    fn lock_is_never_offered_without_a_verified_handler() {
        for can_lock in [Availability::Ready, Availability::Challenge] {
            assert_eq!(
                effective_availability(PowerAction::Lock, can_lock),
                Availability::Blocked(Blocked::LockHandlerMissing)
            );
        }
        // A real refusal keeps its more specific cause instead of being masked
        // by the handler reason.
        assert_eq!(
            effective_availability(PowerAction::Lock, Availability::Blocked(Blocked::LockUnsupported)),
            Availability::Blocked(Blocked::LockUnsupported)
        );
        assert_eq!(
            effective_availability(PowerAction::Sleep, Availability::Ready),
            Availability::Ready
        );
        assert_eq!(
            effective_availability(PowerAction::Restart, Availability::Challenge),
            Availability::Challenge
        );
    }

    #[test]
    fn capability_query_failures_are_never_reported_as_ready() {
        assert_eq!(
            availability_from_failure(PowerAction::Lock, Failure::Blocked(Blocked::Unsupported)),
            Availability::Blocked(Blocked::LockUnsupported)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Sleep, Failure::Blocked(Blocked::Unsupported)),
            Availability::Blocked(Blocked::Unsupported)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Restart, Failure::AuthorizationRequired),
            Availability::Blocked(Blocked::NotPermitted)
        );
        assert_eq!(
            availability_from_failure(PowerAction::ShutDown, Failure::Failed),
            Availability::Blocked(Blocked::Unknown)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Sleep, Failure::Blocked(Blocked::Timeout)),
            Availability::Blocked(Blocked::Timeout)
        );
    }

    #[test]
    fn confirmation_requires_a_loaded_idle_snapshot() {
        let mut status = PowerStatus::default();
        assert_eq!(status.confirm_availability(PowerAction::Sleep), None);
        status.supported = true;
        status.capabilities = Some(Capabilities {
            actions: [
                Availability::Blocked(Blocked::LockHandlerMissing),
                Availability::Challenge,
                Availability::Blocked(Blocked::NotPermitted),
                Availability::Ready,
            ],
        });
        assert_eq!(
            status.confirm_availability(PowerAction::Lock),
            Some(Availability::Blocked(Blocked::LockHandlerMissing))
        );
        assert_eq!(status.confirm_availability(PowerAction::Sleep), Some(Availability::Challenge));
        assert_eq!(
            status.confirm_availability(PowerAction::Restart),
            Some(Availability::Blocked(Blocked::NotPermitted))
        );
        status.loading = true;
        assert_eq!(status.confirm_availability(PowerAction::Sleep), None);
        status.loading = false;
        status.in_flight = Some(PowerAction::Sleep);
        assert_eq!(status.confirm_availability(PowerAction::Sleep), None);
        status.in_flight = None;
        status.indeterminate = Some(PowerAction::ShutDown);
        assert_eq!(status.confirm_availability(PowerAction::Restart), None);
    }

    #[test]
    fn probe_publishes_capabilities_and_only_available_actions_run() {
        let fake = Fake::with([
            Availability::Ready,
            Availability::Challenge,
            Availability::Blocked(Blocked::NotPermitted),
            Availability::Blocked(Blocked::Inhibited),
        ]);
        let monitor = PowerMonitor::with_bus(fake.clone());
        assert!(monitor.snapshot().supported);
        monitor.probe();
        let status = loaded(&monitor);
        let actions = status.capabilities.unwrap().actions;
        // CanLock=true alone is downgraded: no verified handler exists, so
        // Lock is never offered even though the fake said Ready.
        assert_eq!(actions[0], Availability::Blocked(Blocked::LockHandlerMissing));
        assert_eq!(actions[1], Availability::Challenge);
        assert!(!status.loading && status.in_flight.is_none() && status.outcome.is_none());

        assert!(!monitor.perform(PowerAction::Lock));
        assert!(monitor.perform(PowerAction::Sleep));
        let status = wait_for(&monitor, "sleep accepted", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Accepted(PowerAction::Sleep)));
        assert!(status.in_flight.is_none());
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        // Unavailable actions cannot be submitted, even directly.
        assert!(!monitor.perform(PowerAction::Restart));
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn perform_requires_a_loaded_available_snapshot() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        // No probe yet: nothing is offered.
        assert!(!monitor.perform(PowerAction::Restart));
        monitor.probe();
        let status = loaded(&monitor);
        assert_eq!(
            status.capabilities.unwrap().actions[PowerAction::Lock.index()],
            Availability::Blocked(Blocked::LockHandlerMissing)
        );
        assert_eq!(
            status.capabilities.unwrap().actions[PowerAction::Sleep.index()],
            Availability::Ready
        );
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn authorization_denial_names_the_cause_and_is_not_retried() {
        for failure in [
            Failure::AuthorizationRequired,
            Failure::AuthorizationCancelled,
            Failure::NotAuthorized,
            Failure::Failed,
        ] {
            let fake = Fake::ready();
            fake.inside(|inner| inner.result = Err(failure));
            let monitor = PowerMonitor::with_bus(fake.clone());
            monitor.probe();
            loaded(&monitor);
            assert!(monitor.perform(PowerAction::Restart));
            let status = wait_for(&monitor, "refusal", |status| status.outcome.is_some());
            assert_eq!(status.outcome, Some(Outcome::Failed(PowerAction::Restart, failure)));
            assert!(status.in_flight.is_none());
            // No automatic retry, even after the worker is idle again.
            std::thread::sleep(Duration::from_millis(30));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
            assert!(status.capabilities.is_some());
        }
    }

    #[test]
    fn stale_confirmation_is_blocked_by_preflight_and_refreshes_causes() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        // The user still sees Restart as available, but the system now says no.
        fake.inside(|inner| inner.actions[PowerAction::Restart.index()] = Availability::Blocked(Blocked::NotPermitted));
        assert!(monitor.perform(PowerAction::Restart));
        let status = wait_for(&monitor, "preflight refusal", |status| status.outcome.is_some());
        assert_eq!(
            status.outcome,
            Some(Outcome::Failed(PowerAction::Restart, Failure::Blocked(Blocked::NotPermitted)))
        );
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        let actions = status.capabilities.unwrap().actions;
        assert_eq!(actions[PowerAction::Restart.index()], Availability::Blocked(Blocked::NotPermitted));
    }

    #[test]
    fn worker_startup_failure_is_reported_without_a_hanging_probe() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        mark_unavailable(Arc::clone(&monitor.shared));
        monitor.probe();
        let status = monitor.snapshot();
        assert!(!status.loading);
        assert_eq!(
            status.capabilities.unwrap().actions,
            [Availability::Blocked(Blocked::LoginUnavailable); 4]
        );
        assert!(!monitor.perform(PowerAction::Restart));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    fn wait_for_worker_exit(monitor: &PowerMonitor) {
        let start = Instant::now();
        while !monitor.handle.lock().unwrap().as_ref().is_some_and(|worker| worker.is_finished()) {
            assert!(start.elapsed() < Duration::from_secs(3), "fake worker did not terminate");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn w52_worker_spawn_failure_recovers_only_on_explicit_open_and_starts_one_worker() {
        let fake = Fake::ready();
        let bus = fake.clone();
        let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = launches.clone();
        let monitor = PowerMonitor::with_worker_factory(move |shared| {
            if count.fetch_add(1, Ordering::AcqRel) == 0 {
                return Err(std::io::Error::other("synthetic thread spawn failure"));
            }
            let bus = bus.clone();
            spawn_power_worker(shared, "bp-system-power-test-recovered", move || Some(bus))
        });
        monitor.probe_on_open();
        let status = loaded(&monitor);
        assert_eq!(status.capabilities.unwrap().actions, [Availability::Blocked(Blocked::LoginUnavailable); 4]);
        for _ in 0..3 {
            monitor.probe();
            monitor.on_wake_confirmed();
            assert!(!monitor.perform(PowerAction::Restart));
        }
        assert_eq!(launches.load(Ordering::Acquire), 1);
        assert_eq!(fake.inside(|inner| (inner.availability_calls, inner.perform_calls)), (0, 0));

        // Simultaneous explicit requests must coalesce onto one replacement.
        let (first_read, finish_read) = fake.block_availability();
        std::thread::scope(|scope| {
            scope.spawn(|| monitor.probe_on_open());
            scope.spawn(|| monitor.probe_on_open());
        });
        first_read.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(launches.load(Ordering::Acquire), 2);
        assert!(monitor.snapshot().loading);
        finish_read.send(()).unwrap();
        let status = loaded(&monitor);
        assert_eq!(status.confirm_availability(PowerAction::Restart), Some(Availability::Ready));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn w52_runtime_creation_failure_requires_terminated_worker_and_explicit_open() {
        let fake = Fake::ready();
        let bus = fake.clone();
        let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = launches.clone();
        let monitor = PowerMonitor::with_worker_factory(move |shared| {
            let first = count.fetch_add(1, Ordering::AcqRel) == 0;
            let bus = bus.clone();
            spawn_power_worker(shared, "bp-system-power-test-runtime", move || (!first).then_some(bus))
        });
        monitor.probe_on_open();
        wait_for_worker_exit(&monitor);
        assert_eq!(loaded(&monitor).capabilities.unwrap().actions, [Availability::Blocked(Blocked::LoginUnavailable); 4]);
        monitor.probe();
        monitor.on_wake_confirmed();
        assert!(!monitor.perform(PowerAction::Restart));
        assert_eq!(launches.load(Ordering::Acquire), 1);
        monitor.probe_on_open();
        assert_eq!(loaded(&monitor).confirm_availability(PowerAction::Restart), Some(Availability::Ready));
        assert_eq!(launches.load(Ordering::Acquire), 2);
        assert_eq!(fake.inside(|inner| (inner.availability_calls, inner.perform_calls)), (4, 0));
    }

    #[test]
    fn w52_failure_publication_does_not_reap_worker_that_is_still_exiting() {
        let fake = Fake::ready();
        let bus = fake.clone();
        let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = launches.clone();
        let (marked, observed) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let release_slot = Mutex::new(Some(wait_release));
        let monitor = PowerMonitor::with_worker_factory(move |shared| {
            if count.fetch_add(1, Ordering::AcqRel) == 0 {
                let marked = marked.clone();
                let wait_release = release_slot.lock().unwrap().take().unwrap();
                return std::thread::Builder::new().name("bp-system-power-test-exiting".into()).spawn(move || {
                    mark_unavailable(shared);
                    marked.send(()).unwrap();
                    let _ = wait_release.recv();
                });
            }
            let bus = bus.clone();
            spawn_power_worker(shared, "bp-system-power-test-after-exit", move || Some(bus))
        });
        monitor.probe_on_open();
        observed.recv_timeout(Duration::from_secs(2)).unwrap();
        monitor.probe_on_open();
        assert_eq!(launches.load(Ordering::Acquire), 1);
        assert!(!monitor.snapshot().loading);
        release.send(()).unwrap();
        wait_for_worker_exit(&monitor);
        monitor.probe_on_open();
        assert_eq!(loaded(&monitor).confirm_availability(PowerAction::Restart), Some(Availability::Ready));
        assert_eq!(launches.load(Ordering::Acquire), 2);
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn w52_worker_write_panic_recovery_keeps_unknown_and_revokes_original_review() {
        for action in [PowerAction::Restart, PowerAction::ShutDown] {
            let first = Fake::ready();
            first.inside(|inner| inner.panic_on_perform = true);
            let second = Fake::ready();
            let bus_first = first.clone();
            let bus_second = second.clone();
            let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = launches.clone();
            let monitor = PowerMonitor::with_worker_factory(move |shared| {
                let bus = if count.fetch_add(1, Ordering::AcqRel) == 0 { bus_first.clone() } else { bus_second.clone() };
                spawn_power_worker(shared, "bp-system-power-test-write-crash", move || Some(bus))
            });
            monitor.publish_review_scope(Some(test_review_scope()));
            monitor.probe_on_open();
            loaded(&monitor);
            let ticket = monitor.review_power(action).unwrap();
            assert_eq!(monitor.perform_scoped(action, ticket.clone()), Ok(()));
            wait_for_worker_exit(&monitor);
            let status = loaded(&monitor);
            assert_eq!(status.indeterminate, Some(action));
            assert_eq!(status.outcome, Some(Outcome::Unknown(action)));
            assert!(!monitor.review_is_current(&ticket));
            monitor.probe();
            monitor.on_wake_confirmed();
            assert_eq!(launches.load(Ordering::Acquire), 1);
            monitor.probe_on_open();
            let status = loaded(&monitor);
            assert_eq!(launches.load(Ordering::Acquire), 2);
            assert_eq!(status.indeterminate, Some(action));
            assert_eq!(status.outcome, Some(Outcome::Unknown(action)));
            assert_eq!(status.confirm_availability(action), None);
            assert!(monitor.perform_scoped(action, ticket).is_err());
            assert!(monitor.review_power(PowerAction::Sleep).is_none());
            assert!(!monitor.perform(PowerAction::Sleep));
            assert_eq!(first.inside(|inner| inner.perform_calls), 1);
            assert_eq!(second.inside(|inner| (inner.availability_calls, inner.perform_calls)), (4, 0));
        }
    }

    #[test]
    fn sleep_before_queued_probe_skips_the_bus_until_a_fresh_probe() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.set_paused(true);
        monitor.probe();
        let status = wait_for(&monitor, "paused probe dropped", |status| !status.loading);
        assert!(status.capabilities.is_none());
        assert_eq!(fake.inside(|inner| inner.availability_calls), 0);
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);

        monitor.set_paused(false);
        monitor.probe();
        let status = loaded(&monitor);
        assert_eq!(
            status.capabilities.unwrap().actions[PowerAction::Sleep.index()],
            Availability::Ready
        );
        assert!(fake.inside(|inner| inner.availability_calls) > 0);
    }

    #[test]
    fn sleep_during_sent_action_becomes_unknown_without_a_retry() {
        let fake = Fake::ready();
        let (started, release) = fake.block_perform();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::ShutDown));
        started.recv_timeout(Duration::from_secs(2)).expect("worker reached perform");
        monitor.set_paused(true);
        release.send(()).unwrap();
        let status = wait_for(&monitor, "stale result becomes unknown", |status| status.in_flight.is_none());
        // The write was already in the bus when sleep invalidated the
        // generation. It may have been authorized; never report Accepted or
        // Failed, and block a retry until Aurora restarts.
        assert_eq!(status.outcome, Some(Outcome::Unknown(PowerAction::ShutDown)));
        assert_eq!(status.indeterminate, Some(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        monitor.set_paused(false);
        monitor.probe();
        loaded(&monitor);
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert!(!monitor.perform(PowerAction::Sleep));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1, "no automatic retry after wake");
    }

    #[test]
    fn three_sleep_wake_cycles_reprobe_without_replaying_or_stranding_an_action() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        for cycle in 0..3 {
            let status = loaded(&monitor);
            assert_eq!(status.confirm_availability(PowerAction::Sleep), Some(Availability::Ready));
            let timeout = cycle != 0;
            let late = cycle == 2;
            fake.inside(|inner| inner.result = if timeout { Err(Failure::OutcomeUnknown) } else { Ok(()) });
            let (started, release) = fake.block_perform();
            assert!(monitor.perform(PowerAction::Sleep));
            started.recv_timeout(Duration::from_secs(2)).expect("Suspend dispatched");
            monitor.set_paused(true); // PrepareForSleep(true) precedes the method reply.
            assert!(!monitor.perform(PowerAction::Sleep));
            if late {
                monitor.set_paused(false);
                monitor.on_wake_confirmed(); // Resume overtakes the bus timeout.
            }
            release.send(()).unwrap();
            if !late {
                let status = wait_for(&monitor, "Suspend completed", |s| s.in_flight.is_none());
                assert_eq!(status.indeterminate, timeout.then_some(PowerAction::Sleep));
                if timeout {
                    assert_eq!(status.outcome, Some(Outcome::Unknown(PowerAction::Sleep)));
                    assert!(!monitor.perform(PowerAction::Sleep));
                }
                monitor.set_paused(false);
                monitor.on_wake_confirmed();
                // No menu reopen/reprobe needed; the confirmed wake queued it.
            }
            let status = loaded(&monitor);
            assert!(status.indeterminate.is_none() && status.outcome.is_none());
            assert_eq!(status.confirm_availability(PowerAction::Sleep), Some(Availability::Ready));
            assert_eq!(fake.inside(|inner| inner.perform_calls), cycle + 1);
        }
    }

    #[test]
    fn physical_button_cycles_refresh_an_open_menu_without_sending_power_writes() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        for _ in 0..3 {
            monitor.set_paused(true);
            assert!(monitor.snapshot().confirm_availability(PowerAction::Sleep).is_none());
            let (at_probe, release) = fake.block_availability();
            monitor.set_paused(false);
            monitor.on_wake_confirmed();
            at_probe.recv_timeout(Duration::from_secs(2)).expect("wake capability refresh");
            assert!(monitor.snapshot().confirm_availability(PowerAction::Sleep).is_none());
            release.send(()).unwrap();
            assert_eq!(loaded(&monitor).confirm_availability(PowerAction::Sleep), Some(Availability::Ready));
        }
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn wake_during_restart_preflight_without_prepare_edge_revokes_the_write() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        let (started, release) = fake.block_availability();
        assert!(monitor.perform(PowerAction::Restart));
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        monitor.on_wake_confirmed();
        release.send(()).unwrap();
        let status = loaded(&monitor);
        assert!(status.in_flight.is_none());
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn refused_sleep_preserves_keep_alive_and_opening_intent_is_not_remembered() {
        let mut fake = Fake::with([Availability::Blocked(Blocked::Inhibited); 4]);
        let res = execute(
            &mut fake, &Job::Perform { action: PowerAction::Sleep, gate: 0, review: None },
            &|_| true, &|_, _, _| true, Some(&|| panic!("refused Sleep released keep-alive")),
        );
        assert!(matches!(res, JobResult::Perform { attempted: false, .. }));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        let mut modal = ConfirmModal::open(DestructiveAction::SwitchDesktop);
        let ctx = ConfirmContext::default();
        modal.set_focus(ConfirmFocus::Confirm);
        assert!(!modal.review(ctx));
        assert_eq!(modal.try_confirm(ctx), None);
        assert_eq!(modal.focus(), ConfirmFocus::Cancel);
        modal.set_focus(ConfirmFocus::Confirm);
        assert_eq!(modal.try_confirm(ctx), Some(DestructiveAction::SwitchDesktop));
    }

    #[test]
    fn confirmed_wake_never_clears_indeterminate_restart_or_shutdown() {
        for action in [PowerAction::Restart, PowerAction::ShutDown] {
            let fake = Fake::ready();
            fake.inside(|inner| inner.result = Err(Failure::OutcomeUnknown));
            let monitor = PowerMonitor::with_bus(fake.clone());
            monitor.probe();
            loaded(&monitor);
            assert!(monitor.perform(action));
            wait_for(&monitor, "unknown action", |s| s.indeterminate == Some(action));
            monitor.set_paused(true);
            monitor.set_paused(false);
            monitor.on_wake_confirmed();
            monitor.probe();
            let status = loaded(&monitor);
            assert_eq!(status.indeterminate, Some(action));
            assert_eq!(status.outcome, Some(Outcome::Unknown(action)));
            assert!(!monitor.perform(PowerAction::Sleep) && !monitor.perform(action));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
        }
    }

    #[test]
    fn sleep_before_sent_perform_never_executes_after_wake_and_reentry() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        // Hold the worker inside preflight so the confirmed Perform is still
        // queued and has not reached the write when sleep happens.
        let (started, release) = fake.block_availability();
        assert!(monitor.perform(PowerAction::Restart));
        started.recv_timeout(Duration::from_secs(2)).expect("worker reached preflight");
        monitor.set_paused(true);
        // Wake and re-enter System power: probe() refreshes the gate while the
        // old Perform is still queued.
        monitor.set_paused(false);
        monitor.probe();
        release.send(()).unwrap();
        let status = wait_for(&monitor, "fresh probe after stale perform", |status| {
            !status.loading && status.capabilities.is_some() && status.in_flight.is_none()
        });
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0, "old confirm must not execute after wake");
        assert_eq!(
            status.capabilities.unwrap().actions[PowerAction::Restart.index()],
            Availability::Ready
        );
        // Only a fresh confirmation in the new generation may write.
        assert!(monitor.perform(PowerAction::Restart));
        let status = wait_for(&monitor, "new action accepted", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Accepted(PowerAction::Restart)));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn unknown_outcome_blocks_retries_and_survives_refresh() {
        let fake = Fake::ready();
        fake.inside(|inner| inner.result = Err(Failure::OutcomeUnknown));
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::Restart));
        let status = wait_for(&monitor, "unknown outcome", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Unknown(PowerAction::Restart)));
        assert_eq!(status.indeterminate, Some(PowerAction::Restart));
        assert!(status.in_flight.is_none());
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        // A read-only refresh must not clear the safety block; no retry is
        // allowed until Aurora restarts (or a future verified reconciliation).
        monitor.probe();
        let status = loaded(&monitor);
        assert_eq!(status.indeterminate, Some(PowerAction::Restart));
        assert_eq!(status.outcome, Some(Outcome::Unknown(PowerAction::Restart)));
        assert!(!monitor.perform(PowerAction::Restart));
        assert!(!monitor.perform(PowerAction::Sleep));
        monitor.clear_outcome();
        assert!(!monitor.perform(PowerAction::Restart));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn worker_panic_becomes_unknown_not_a_hanging_loading_state() {
        let fake = Fake::ready();
        fake.inside(|inner| inner.panic_on_perform = true);
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::Restart));
        let status = wait_for(&monitor, "worker panic handled", |status| {
            status.outcome.is_some() && status.in_flight.is_none()
        });
        assert_eq!(status.outcome, Some(Outcome::Unknown(PowerAction::Restart)));
        assert_eq!(status.indeterminate, Some(PowerAction::Restart));
        assert!(!status.loading);
        assert!(!monitor.perform(PowerAction::Restart));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn duplicate_requests_are_rejected_while_one_is_in_flight() {
        let fake = Fake::ready();
        let (started, release) = fake.block_perform();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::Restart));
        started.recv_timeout(Duration::from_secs(2)).expect("worker reached perform");
        assert!(!monitor.perform(PowerAction::Restart));
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
        release.send(()).unwrap();
        let status = wait_for(&monitor, "accepted", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Accepted(PowerAction::Restart)));
    }

    #[test]
    fn destructive_modals_always_default_focus_to_cancel() {
        for action in DestructiveAction::ALL {
            let ctx = ConfirmContext {
                account: 76561198000000001,
                active_download: None,
                playing: None,
                power_availability: action.power_action().map(|_| Availability::Ready),
            };
            let mut modal = ConfirmModal::open(action);
            assert_eq!(modal.action(), action);
            assert_eq!(modal.focus(), ConfirmFocus::Cancel, "{action:?} must default focus to Cancel");
            assert!(!modal.is_invalidated());

            // First frame records the reviewed snapshot; still cannot confirm.
            assert!(!modal.review(ctx));
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);
            assert_eq!(modal.try_confirm(ctx), None, "{action:?} must not confirm while focused on Cancel");

            // Explicit move to Confirm allows confirmation once reviewed.
            modal.set_focus(ConfirmFocus::Confirm);
            assert_eq!(modal.try_confirm(ctx), Some(action));
            assert!(modal.is_invalidated());
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);
            // A consumed modal cannot be confirmed twice.
            modal.set_focus(ConfirmFocus::Confirm);
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);
            assert_eq!(modal.try_confirm(ctx), None);
        }
    }

    #[test]
    fn new_active_download_invalidates_stale_confirmation_modals() {
        for action in DestructiveAction::ALL {
            let idle = ConfirmContext {
                account: 42,
                active_download: None,
                playing: None,
                power_availability: action.power_action().map(|_| Availability::Ready),
            };
            let mut modal = ConfirmModal::open(action);
            assert!(!modal.review(idle));
            assert!(modal.review(idle));
            modal.set_focus(ConfirmFocus::Confirm);

            // A newly started active download invalidates the stale modal and
            // snaps focus back to Cancel immediately.
            let with_download = ConfirmContext { active_download: Some(730), ..idle };
            assert!(!modal.review(with_download));
            assert!(modal.is_invalidated());
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);
            assert_eq!(modal.try_confirm(with_download), None);

            // Switching from one active download to another also invalidates.
            let mut modal = ConfirmModal::open(action);
            assert!(!modal.review(with_download));
            assert!(modal.review(with_download));
            modal.set_focus(ConfirmFocus::Confirm);
            let next_download = ConfirmContext { active_download: Some(570), ..idle };
            assert_eq!(modal.try_confirm(next_download), None);
            assert!(modal.is_invalidated());
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);
        }

        // Verify live client::State extraction tracks active downloads and queue.
        let mut state = client::State::default();
        assert_eq!(active_download_id(&state), None);
        state.download_queue = vec![900, 800];
        assert_eq!(active_download_id(&state), Some(900));
        state.downloads.insert(
            730,
            model::DownloadStatus {
                app_id: 730,
                phase: model::DownloadPhase::Downloading,
                ..Default::default()
            },
        );
        assert_eq!(active_download_id(&state), Some(730));
        state.downloads.get_mut(&730).unwrap().phase = model::DownloadPhase::Done;
        assert_eq!(active_download_id(&state), Some(900));
        state.downloads.insert(
            570,
            model::DownloadStatus {
                app_id: 570,
                phase: model::DownloadPhase::Failed,
                ..Default::default()
            },
        );
        assert_eq!(active_download_id(&state), Some(900));
    }

    #[test]
    fn s08_08_active_download_start_invalidates_stale_power_confirm_modal() {
        use model::{DownloadPhase, DownloadStatus};
        let mut state = client::State::default();
        state.downloads.insert(2, DownloadStatus { app_id: 2, phase: DownloadPhase::Preparing, ..Default::default() });
        let observed = DownloadConsent::capture(&state);
        let mut modal = ConfirmModal::open(DestructiveAction::PowerOff);
        let ctx = ConfirmContext { active_download: Some(2), power_availability: Some(Availability::Ready), ..Default::default() };
        assert!(!modal.review(ctx));
        assert!(modal.review(ctx));
        modal.set_focus(ConfirmFocus::Confirm);
        state.downloads.get_mut(&2).unwrap().phase = DownloadPhase::Downloading;
        assert!(!observed.recheck_modal(&state, &mut modal));
        assert_eq!(modal.focus(), ConfirmFocus::Cancel);
        assert_eq!(modal.try_confirm(ctx), None);
        // A later update that matches the original observation cannot re-arm this modal.
        state.downloads.get_mut(&2).unwrap().phase = DownloadPhase::Preparing;
        assert!(!observed.recheck_modal(&state, &mut modal));
    }

    #[test]
    fn w20_active_job_start_or_same_id_resume_revokes_exit_shutdown_restart() {
        use model::{DownloadPhase, DownloadStatus};
        for action in [DestructiveAction::ExitAurora, DestructiveAction::PowerOff, DestructiveAction::Restart] {
            for start_new in [false, true] {
                let mut state = client::State::default();
                state.downloads.insert(1, DownloadStatus { app_id: 1, phase: DownloadPhase::Downloading, ..Default::default() });
                state.downloads.insert(2, DownloadStatus { app_id: 2, paused: true, phase: DownloadPhase::Downloading, ..Default::default() });
                let before = DownloadConsent::capture(&state);
                let mut modal = ConfirmModal::open(action);
                let ctx = ConfirmContext { active_download: active_download_id(&state),
                    power_availability: action.power_action().map(|_| Availability::Ready), ..Default::default() };
                assert!(!modal.review(ctx)); assert!(modal.review(ctx));
                modal.set_focus(ConfirmFocus::Confirm);
                state.downloads.get_mut(&1).unwrap().downloaded += 32;
                assert!(before.recheck_modal(&state, &mut modal)); // byte progress alone is not a new transfer
                if start_new {
                    state.downloads.insert(3, DownloadStatus { app_id: 3, phase: DownloadPhase::Preparing, ..Default::default() });
                } else { state.downloads.get_mut(&2).unwrap().paused = false; }
                assert_eq!(active_download_id(&state), ctx.active_download);
                assert!(!before.recheck_modal(&state, &mut modal));
                assert_eq!(modal.focus(), ConfirmFocus::Cancel);
                modal.set_focus(ConfirmFocus::Confirm);
                assert_eq!(modal.try_confirm(ctx), None);
            }
        }
    }

    #[test]
    fn power_modals_and_worker_enforce_honest_lock_and_capability_restrictions() {
        let mut status = PowerStatus {
            supported: true,
            loading: false,
            capabilities: Some(Capabilities {
                actions: [
                    Availability::Ready,
                    Availability::Challenge,
                    Availability::Blocked(Blocked::Inhibited),
                    Availability::Ready,
                ],
            }),
            in_flight: None,
            indeterminate: None,
            outcome: None,
        };
        // Lock is never honestly available without a verified handler.
        assert_eq!(
            status.confirm_availability(PowerAction::Lock),
            Some(Availability::Blocked(Blocked::LockHandlerMissing))
        );
        // Blocked Restart cannot open a modal; Challenge Sleep and Ready PowerOff can,
        // both defaulting to Cancel.
        assert_eq!(ConfirmModal::open_for_status(DestructiveAction::Restart, &status), None);
        let sleep_modal = ConfirmModal::open_for_status(DestructiveAction::Sleep, &status).unwrap();
        assert_eq!(sleep_modal.focus(), ConfirmFocus::Cancel);
        let poweroff_modal = ConfirmModal::open_for_status(DestructiveAction::PowerOff, &status).unwrap();
        assert_eq!(poweroff_modal.focus(), ConfirmFocus::Cancel);

        // Capability downgrade while open revokes the modal without faking execution.
        let mut state = client::State::default();
        state.steam_id = 99;
        let ready_ctx = ConfirmContext::for_action(DestructiveAction::PowerOff, &state, &status);
        let mut modal = ConfirmModal::open_for_status(DestructiveAction::PowerOff, &status).unwrap();
        assert!(!modal.review(ready_ctx));
        assert!(modal.review(ready_ctx));
        modal.set_focus(ConfirmFocus::Confirm);
        status.capabilities.as_mut().unwrap().actions[PowerAction::ShutDown.index()] =
            Availability::Blocked(Blocked::NotPermitted);
        let blocked_ctx = ConfirmContext::for_action(DestructiveAction::PowerOff, &state, &status);
        assert_eq!(modal.try_confirm(blocked_ctx), None);
        assert!(modal.is_invalidated());
        assert_eq!(modal.focus(), ConfirmFocus::Cancel);

        // Defense-in-depth inside execute(): even a direct Lock job never calls bus.perform().
        let mut fake = Fake::ready();
        let result = execute(
            &mut fake, &Job::Perform { action: PowerAction::Lock, gate: 0, review: None },
            &|_| true, &|_, _, _| true, None,
        );
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        match result {
            JobResult::Perform { action, result, attempted, .. } => {
                assert_eq!(action, PowerAction::Lock);
                assert_eq!(result, Err(Failure::Blocked(Blocked::LockHandlerMissing)));
                assert!(!attempted);
            }
            _ => panic!("expected blocked Perform result for Lock"),
        }
        assert_eq!(
            classify_error_name("org.freedesktop.login1.InsufficientPermissions", None),
            Failure::NotAuthorized
        );
    }

    #[test]
    fn s03_power_actions_require_explicit_confirmation_gate_never_single_click() {
        let ready_status = PowerStatus {
            supported: true,
            loading: false,
            capabilities: Some(Capabilities {
                actions: [
                    Availability::Blocked(Blocked::LockHandlerMissing),
                    Availability::Ready,
                    Availability::Ready,
                    Availability::Ready,
                ],
            }),
            in_flight: None,
            indeterminate: None,
            outcome: None,
        };
        let state = client::State::default();

        for action in [DestructiveAction::Sleep, DestructiveAction::Restart, DestructiveAction::PowerOff] {
            let ctx = ConfirmContext::for_action(action, &state, &ready_status);
            let mut modal = ConfirmModal::open_for_status(action, &ready_status)
                .expect("available power action opens confirmation modal");
            assert_eq!(modal.focus(), ConfirmFocus::Cancel);

            // Single-click / unreviewed confirmation cannot fire, even if focus is forced to Confirm.
            modal.set_focus(ConfirmFocus::Confirm);
            assert_eq!(modal.try_confirm(ctx), None, "{action:?} must not fire on first frame");

            // Switching back to Cancel never fires even after review.
            modal.set_focus(ConfirmFocus::Cancel);
            assert_eq!(modal.try_confirm(ctx), None);

            // Only explicit focus on Confirm after review fires once.
            modal.set_focus(ConfirmFocus::Confirm);
            assert_eq!(modal.try_confirm(ctx), Some(action));
            assert_eq!(modal.try_confirm(ctx), None);
        }

        // Missing logind D-Bus blocks modal creation and direct execution cleanly.
        let unavailable = PowerStatus {
            supported: true,
            loading: false,
            capabilities: Some(Capabilities {
                actions: [Availability::Blocked(Blocked::LoginUnavailable); 4],
            }),
            in_flight: None,
            indeterminate: None,
            outcome: None,
        };
        for action in [DestructiveAction::Sleep, DestructiveAction::Restart, DestructiveAction::PowerOff] {
            assert_eq!(ConfirmModal::open_for_status(action, &unavailable), None);
        }
    }

    #[test]
    fn s03_post_wake_resume_resets_stale_power_state_and_missing_logind_never_hangs() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::Sleep));
        let accepted = wait_for(&monitor, "sleep accepted", |s| s.outcome.is_some());
        assert_eq!(accepted.outcome, Some(Outcome::Accepted(PowerAction::Sleep)));

        // Simulate suspend/wake while the worker is idle: stale pre-sleep capabilities
        // and outcomes must disappear immediately without hanging or executing anything.
        monitor.set_paused(true);
        let stale = monitor.snapshot();
        assert!(stale.capabilities.is_none());
        assert!(stale.outcome.is_none());
        assert_eq!(stale.confirm_availability(PowerAction::ShutDown), None);
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        // After wake, a fresh probe restores live capabilities cleanly.
        monitor.set_paused(false);
        monitor.probe();
        let resumed = loaded(&monitor);
        assert_eq!(
            resumed.confirm_availability(PowerAction::Restart),
            Some(Availability::Ready)
        );
        assert!(resumed.outcome.is_none());

        // Missing logind D-Bus resolves promptly to LoginUnavailable without hanging.
        let missing_bus = Fake::with([Availability::Blocked(Blocked::LoginUnavailable); 4]);
        let missing_monitor = PowerMonitor::with_bus(missing_bus.clone());
        missing_monitor.probe();
        let status = loaded(&missing_monitor);
        assert!(!status.loading);
        assert_eq!(
            status.capabilities.unwrap().actions,
            [Availability::Blocked(Blocked::LoginUnavailable); 4]
        );
        assert!(!missing_monitor.perform(PowerAction::Sleep));
        assert!(!missing_monitor.perform(PowerAction::Restart));
        assert!(!missing_monitor.perform(PowerAction::ShutDown));
        assert_eq!(missing_bus.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn s03_npu_and_vela_npu_power_knobs_are_strictly_excluded() {
        for forbidden in [
            "/sys/class/devfreq/vela-npu/governor",
            "/sys/devices/platform/vela_npu/power",
            "/etc/odin3-npu/power.conf",
            "/sys/kernel/odin_npu_power",
            "/sys/class/misc/fastdsp",
            "/sys/class/remoteproc/cdsp/state",
            "/sys/class/npu/power",
            "VELA-NPU",
        ] {
            assert!(is_forbidden_npu_power_path(forbidden), "expected forbidden: {forbidden}");
        }
        for allowed in [
            "",
            "/sys/class/backlight/panel0-backlight/brightness",
            "/run/dbus/system_bus_socket",
            "/sys/class/power_supply/battery/uevent",
        ] {
            assert!(!is_forbidden_npu_power_path(allowed), "unexpectedly forbidden: {allowed}");
        }
    }

    #[test]
    fn a04_idle_profiles_switch_without_conflating_input_or_timers() {
        use crate::bigpicture::system::display_ergonomics::PowerSleepPolicy;
        let saved = PowerSleepPolicy {
            ac_dim_mins: 0,
            ac_sleep_mins: 60,
            battery_dim_mins: 5,
            battery_sleep_mins: 15,
            ..PowerSleepPolicy::default()
        };

        assert_eq!(parse_idle_power_source(" online\n").map(|s| s.timers(saved)), Some((0, 60)));
        assert_eq!(parse_idle_power_source("offline").map(|s| s.timers(saved)), Some((5, 15)));
        assert_eq!(parse_idle_power_source("1").map(|s| s.timers(saved)), Some((0, 60)));
        assert_eq!(parse_idle_power_source(""), None);
        assert_eq!(parse_idle_power_source("online\noffline"), None);
        assert_eq!(parse_idle_power_source("Full"), None);
    }

    #[test]
    fn a04_idle_lock_readback_checks_owner_scope_and_block_mode() {
        let sample = |what: &str, who: &str, mode: &str, uid, pid| InhibitorEntry {
            what: what.into(),
            who: who.into(),
            why: String::new(),
            mode: mode.into(),
            uid,
            pid,
        };
        let wrong = [
            sample("idle:sleep", "Aurora", "block", 1000, 44),
            sample("idle:sleep", "Aurora", "block", 1001, 42),
            sample("idle:sleep", "other", "block", 1000, 42),
            sample("sleep", "Aurora", "delay", 1000, 42),
            sample("lid:sleep-extra", "Aurora", "block", 1000, 42),
        ];
        assert_eq!(read_own_idle_lock_scope(&wrong, 42, 1000), IdleLockScope::default());
        let mut rows = Vec::from(wrong);
        rows.push(sample("idle", "Aurora", "block", 1000, 42));
        assert_eq!(read_own_idle_lock_scope(&rows, 42, 1000), IdleLockScope { idle: true, sleep: false });
        rows.push(sample("sleep:idle", "Aurora", "block", 1000, 42));
        assert_eq!(read_own_idle_lock_scope(&rows, 42, 1000), IdleLockScope { idle: true, sleep: true });
    }

    #[test]
    fn self_inhibitor_filter_allows_manual_sleep_and_blocks_foreign_inhibitors() {
        let my_pid = 4242u32;
        let aurora_own = InhibitorEntry {
            what: "idle:sleep".into(),
            who: "Aurora".into(),
            why: "Aurora power policy set to Never sleep".into(),
            mode: "block".into(),
            uid: 1000,
            pid: my_pid,
        };
        let aurora_delay = InhibitorEntry {
            what: "sleep".into(),
            who: "Aurora".into(),
            why: "Release controller intercept".into(),
            mode: "delay".into(),
            uid: 1000,
            pid: my_pid,
        };
        let foreign_sleep_block = InhibitorEntry {
            what: "sleep".into(),
            who: "systemd-update".into(),
            why: "Firmware update in progress".into(),
            mode: "block".into(),
            uid: 0,
            pid: 9999,
        };
        let foreign_idle_only = InhibitorEntry {
            what: "idle".into(),
            who: "media-player".into(),
            why: "Video playback".into(),
            mode: "block".into(),
            uid: 1000,
            pid: 8888,
        };

        // Aurora's own keep-alive block does NOT self-disable Power Menu Sleep.
        assert_eq!(
            resolve_suspend_inhibitor_availability(
                "inhibitor-blocked",
                &[aurora_own.clone(), aurora_delay.clone()],
                my_pid
            ),
            Availability::Ready
        );
        assert_eq!(
            resolve_suspend_inhibitor_availability(
                "challenge-inhibitor-blocked",
                &[aurora_own.clone()],
                my_pid
            ),
            Availability::Challenge
        );
        // Foreign idle-only block does not block manual sleep either.
        assert_eq!(
            resolve_suspend_inhibitor_availability(
                "inhibitor-blocked",
                &[aurora_own.clone(), foreign_idle_only],
                my_pid
            ),
            Availability::Ready
        );
        let mut weak_foreign = foreign_sleep_block.clone();
        weak_foreign.mode = "block-weak".into();
        assert_eq!(resolve_suspend_inhibitor_availability("inhibitor-blocked",
            &[aurora_own.clone(), weak_foreign], my_pid), Availability::Blocked(Blocked::Inhibited));
        assert_eq!(resolve_suspend_inhibitor_availability("future-unknown-inhibitor-state",
            &[aurora_own.clone()], my_pid), Availability::Blocked(Blocked::Inhibited));
        // Foreign sleep block MUST stay Blocked::Inhibited.
        assert_eq!(
            resolve_suspend_inhibitor_availability(
                "inhibitor-blocked",
                &[aurora_own, foreign_sleep_block],
                my_pid
            ),
            Availability::Blocked(Blocked::Inhibited)
        );
        // Unknown inhibitor (empty list) stays conservatively Blocked::Inhibited.
        assert_eq!(
            resolve_suspend_inhibitor_availability("inhibitor-blocked", &[], my_pid),
            Availability::Blocked(Blocked::Inhibited)
        );

        // Pre-sleep hook is invoked immediately before PowerAction::Sleep executes.
        let bus = Fake::with([Availability::Ready; 4]);
        let monitor = PowerMonitor::with_bus(bus);
        let hook_ran = Arc::new(AtomicBool::new(false));
        let hook_flag = Arc::clone(&hook_ran);
        monitor.set_pre_sleep_hook(Arc::new(move || {
            hook_flag.store(true, Ordering::Release);
        }));
        monitor.probe();
        let _ = loaded(&monitor);
        assert!(monitor.perform(PowerAction::Sleep));
        let _ = wait_for(&monitor, "sleep accepted", |s| s.outcome.is_some());
        assert!(hook_ran.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[test]
fn w11_idle_source_and_lock_readback_are_independent_and_fail_closed() {
    assert_eq!(parse_idle_power_source("online\n"), Some(IdlePowerSource::Ac));
    assert_eq!(parse_idle_power_source("offline"), Some(IdlePowerSource::Battery));
    assert_eq!(parse_idle_power_source("Full"), None);
    assert_eq!(parse_idle_power_source("online\noffline"), None);
    let row = |what: &str, who: &str, mode: &str, uid, pid| InhibitorEntry {
        what: what.to_owned(), who: who.to_owned(), why: String::new(), mode: mode.to_owned(), uid, pid,
    };
    let rows = [row("idle", "Aurora", "block", 11, 7),
        row("sleep", "Aurora", "delay", 11, 7), row("sleep", "other", "block", 11, 7),
        row("sleep", "Aurora", "block", 11, 8), row("sleep", "Aurora", "block", 12, 7)];
    assert_eq!(read_own_idle_lock_scope(&rows, 7, 11), IdleLockScope { idle: true, sleep: false });
    assert_eq!(read_own_idle_lock_scope(&[row("sleep", "Aurora", "block-weak", 11, 7)], 7, 11), IdleLockScope::default());
}

#[cfg(test)]
#[test]
fn w52_group_local_session_requires_all_three_exact_observations() {
    for active in [false, true] {
        for remote in [false, true] {
            for locked in [false, true] {
                let observed = DiscussionLocalSession {
                    owner: ":synthetic".into(), session: "/synthetic".into(), active, remote, locked
                };
                assert_eq!(observed.is_clear(), active && !remote && !locked);
            }
        }
    }
}
