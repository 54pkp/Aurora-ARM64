//! Read-only, advisory KMS plane state check for `--drm` launches on Odin 3.
//!
//! Hot-switching from Gamescope to Aurora Sway on `msm_dpu` can leave KMS plane
//! `rotation` (e.g. `DRM_MODE_ROTATE_270` = 8) and `COLOR_PIPELINE` (`!= 0`)
//! set on primary/overlay planes. The three packaged capabilities distinguish
//! stock, the rotation-only patch and the private takeover reset v2.
//!
//! This probe never mutates KMS state, never runs in `--virtual` (headless)
//! mode, closes its read-only DRM file descriptor immediately before Sway
//! starts, and never changes the display state. The prelaunch sysfs readiness
//! poll is deadline-bounded and cancellable by its caller.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const DRM_MODE_ROTATE_0: u64 = 1 << 0;
const DRM_MODE_ROTATE_90: u64 = 1 << 1;
const DRM_MODE_ROTATE_180: u64 = 1 << 2;
const DRM_MODE_ROTATE_270: u64 = 1 << 3;
const DRM_MODE_REFLECT_X: u64 = 1 << 4;
const DRM_MODE_REFLECT_Y: u64 = 1 << 5;

const DRM_IOCTL_BASE: u32 = b'd' as u32;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
const DRM_CLIENT_CAP_ATOMIC: u64 = 3;
const DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE: u64 = 7;

const DRM_MODE_OBJECT_PLANE: u32 = 0xeeee_eeee;
const DRM_PROP_NAME_LEN: usize = 32;
const MAX_PLANES: usize = 256;
const MAX_PROPS: usize = 512;

const fn drm_ioc<T>(dir: u32, nr: u32) -> libc::Ioctl {
    let size = std::mem::size_of::<T>() as u32;
    let raw = (dir << 30) | (size << 16) | (DRM_IOCTL_BASE << 8) | nr;
    raw as libc::Ioctl
}

// Fields match the Linux DRM UAPI struct layouts read/written by ioctl.
#[repr(C)]
struct DrmSetClientCap {
    capability: u64,
    value: u64,
}

#[repr(C)]
struct DrmModeGetPlaneRes {
    plane_id_ptr: u64,
    count_planes: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeListLessees {
    count_lessees: u32,
    pad: u32,
    lessees_ptr: u64,
}

#[repr(C)]
struct DrmModeObjGetProperties {
    props_ptr: u64,
    prop_values_ptr: u64,
    count_props: u32,
    obj_id: u32,
    obj_type: u32,
    _pad: u32,
}

#[repr(C)]
struct DrmModeGetProperty {
    values_ptr: u64,
    enum_blob_ptr: u64,
    prop_id: u32,
    flags: u32,
    name: [u8; DRM_PROP_NAME_LEN],
    count_values: u32,
    count_enum_blobs: u32,
}

const DRM_IOCTL_SET_CLIENT_CAP: libc::Ioctl = drm_ioc::<DrmSetClientCap>(IOC_WRITE, 0x0d);
const DRM_IOCTL_MODE_GETPROPERTY: libc::Ioctl = drm_ioc::<DrmModeGetProperty>(IOC_READ | IOC_WRITE, 0xaa);
const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::Ioctl = drm_ioc::<DrmModeGetPlaneRes>(IOC_READ | IOC_WRITE, 0xb5);
const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::Ioctl = drm_ioc::<DrmModeObjGetProperties>(IOC_READ | IOC_WRITE, 0xb9);
const DRM_IOCTL_MODE_LIST_LESSEES: libc::Ioctl = drm_ioc::<DrmModeListLessees>(IOC_READ | IOC_WRITE, 0xc7);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaneKind {
    Overlay,
    Primary,
    Cursor,
    Other,
}

impl PlaneKind {
    fn from_drm(value: u64) -> Self {
        match value {
            0 => Self::Overlay,
            1 => Self::Primary,
            2 => Self::Cursor,
            _ => Self::Other,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Overlay => "overlay",
            Self::Primary => "primary",
            Self::Cursor => "cursor",
            Self::Other => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlaneSnapshot {
    id: u32,
    kind: Option<PlaneKind>,
    crtc_id: Option<u64>,
    rotation: Option<u64>,
    color_pipeline: Option<u64>,
}

impl PlaneSnapshot {
    fn stale_rotation(&self) -> Option<u64> {
        self.rotation.filter(|&rot| is_stale_rotation(rot))
    }

    fn stale_color_pipeline(&self) -> Option<u64> {
        self.color_pipeline.filter(|&pipeline| is_stale_color_pipeline(pipeline))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StalePlane {
    id: u32,
    kind: Option<PlaneKind>,
    crtc_id: Option<u64>,
    rotation: Option<u64>,
    color_pipeline: Option<u64>,
}

impl StalePlane {
    fn describe(&self) -> String {
        let mut meta = Vec::new();
        if let Some(kind) = self.kind {
            meta.push(kind.label().to_owned());
        }
        if let Some(crtc) = self.crtc_id.filter(|&c| c != 0) {
            meta.push(format!("crtc={crtc}"));
        }
        let mut props = Vec::new();
        if let Some(rot) = self.rotation {
            props.push(format!("rotation={}", format_rotation(rot)));
        }
        if let Some(pipeline) = self.color_pipeline {
            props.push(format!("COLOR_PIPELINE={pipeline}"));
        }
        if meta.is_empty() {
            format!("plane {}: {}", self.id, props.join(", "))
        } else {
            format!("plane {} ({}): {}", self.id, meta.join(", "), props.join(", "))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WlrootsResetCaps {
    Stock,
    PatchedRotationOnly,
    PatchedColorPipelineReset,
}

pub(super) fn detect_wlroots_caps(lib_path: &Path) -> WlrootsResetCaps {
    const LIMIT: u64 = 16 * 1024 * 1024;
    const V2: &[u8] = b"odin_color_pipeline_reset_v2";
    const ROTATION: &[u8] = b"WLR_ODIN_SCANOUT_ROTATION";
    let detect = || -> io::Result<WlrootsResetCaps> {
        let mut file = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(lib_path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Ok(WlrootsResetCaps::Stock);
        }
        // Probe bytes only. Never dlopen a candidate or follow the package link.
        let mut bytes = Vec::new();
        (&mut file).take(LIMIT).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != meta.len() || file.metadata()?.len() != meta.len() {
            return Ok(WlrootsResetCaps::Stock);
        }
        let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        Ok(if contains(V2) { WlrootsResetCaps::PatchedColorPipelineReset }
           else if contains(ROTATION) { WlrootsResetCaps::PatchedRotationOnly }
           else { WlrootsResetCaps::Stock })
    };
    detect().unwrap_or(WlrootsResetCaps::Stock)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeReport {
    card: PathBuf,
    planes_checked: usize,
    stale: Vec<StalePlane>,
}

impl ProbeReport {
    fn from_snapshots(card: PathBuf, snapshots: &[PlaneSnapshot]) -> Self {
        let stale = snapshots
            .iter()
            .filter_map(|plane| {
                let rotation = plane.stale_rotation();
                let color_pipeline = plane.stale_color_pipeline();
                if rotation.is_none() && color_pipeline.is_none() {
                    return None;
                }
                Some(StalePlane {
                    id: plane.id,
                    kind: plane.kind,
                    crtc_id: plane.crtc_id,
                    rotation,
                    color_pipeline,
                })
            })
            .collect();
        Self {
            card,
            planes_checked: snapshots.len(),
            stale,
        }
    }

    fn has_stale_rotation(&self) -> bool {
        self.stale.iter().any(|p| p.rotation.is_some())
    }

    fn has_stale_color_pipeline(&self) -> bool {
        self.stale.iter().any(|p| p.color_pipeline.is_some())
    }

    fn advisory_messages_for_caps(&self, caps: WlrootsResetCaps) -> Vec<String> {
        if caps != WlrootsResetCaps::PatchedColorPipelineReset {
            return self.advisory_messages(caps == WlrootsResetCaps::PatchedRotationOnly);
        }
        let mut lines = self.advisory_messages(true);
        if let Some(advice) = lines.get_mut(1) {
            *advice = "aurora-sway: patched wlroots takeover reset v2 handles stale rotation and COLOR_PIPELINE on first active commit; verifying the actual output".to_owned();
        }
        lines
    }

    fn advisory_messages(&self, using_patched_wlroots: bool) -> Vec<String> {
        if self.stale.is_empty() {
            return Vec::new();
        }
        let details: Vec<String> = self.stale.iter().map(StalePlane::describe).collect();
        let mut messages = vec![format!(
            "aurora-sway: warning: stale KMS plane state on {} ({}/{} planes): {}",
            self.card.display(),
            self.stale.len(),
            self.planes_checked,
            details.join("; "),
        )];
        if self.has_stale_color_pipeline() {
            messages.push(
                format!("aurora-sway: safeguard: {} does not reset stale COLOR_PIPELINE != 0 left by Gamescope; \
                         recover with a clean boot directly into Aurora Sway if takeover fails",
                        if using_patched_wlroots { "rotation-only wlroots" } else { "stock wlroots" }),
            );
        } else if self.has_stale_rotation() && using_patched_wlroots {
            messages.push(
                "aurora-sway: safeguard: patched wlroots resets stale KMS plane rotation to DRM_MODE_ROTATE_0 \
                 on active atomic commits; if display startup still fails after hot-switching from Gamescope, \
                 recover with a clean boot directly into Aurora Sway"
                    .to_owned(),
            );
        } else if self.has_stale_rotation() {
            messages.push(
                "aurora-sway: safeguard: stock wlroots (--stock) does not reset stale KMS plane rotation \
                 and may hit DRM atomic commit -EINVAL or a black screen; use the default patched Odin Sway \
                 path or recover with a clean boot directly into Aurora Sway (avoid hot-switching from Gamescope)"
                    .to_owned(),
            );
        }
        messages
    }
}

/// The injected snapshot, signals, liveness and clock keep the stop policy testable.
async fn graceful_stop_gamescope<T, W>(
    pids: &[T], mut signal: impl FnMut(&T, i32), mut alive: impl FnMut(&T) -> bool,
    mut wait: impl FnMut(Duration) -> W,
) where W: std::future::Future<Output = ()> {
    for pid in pids.iter().filter(|p| alive(p)) {
        signal(pid, libc::SIGTERM);
    }
    let step = Duration::from_millis(100);
    for _ in 0..30 {
        if !pids.iter().any(&mut alive) { return; }
        wait(step).await;
    }
    let mut forced = false;
    for pid in pids.iter().filter(|p| alive(p)) {
        signal(pid, libc::SIGKILL);
        forced = true;
    }
    if forced { wait(step).await; }
}

struct GamescopePid { pid: libc::pid_t, fd: OwnedFd }

fn pinned_alive(p: &GamescopePid) -> bool {
    let mut poll = libc::pollfd { fd: p.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: the pidfd is live and poll points to one initialized element.
    unsafe { libc::poll(&mut poll, 1, 0) == 0 }
}

fn login_session(path: &Path) -> Option<u32> {
    fs::read_to_string(path.join("sessionid")).ok()?.trim().parse::<u32>().ok()
        .filter(|&n| n != u32::MAX)
}

fn owned_gamescope(pid: libc::pid_t, uid: u32, sid: libc::pid_t, login: Option<u32>) -> bool {
    let proc = Path::new("/proc").join(pid.to_string());
    if !fs::metadata(&proc).is_ok_and(|m| m.uid() == uid) || !fs::read_link(proc.join("exe"))
        .is_ok_and(|exe| matches!(exe.file_name().and_then(OsStr::to_str), Some("gamescope" | "gamescope-wl")))
    { return false; }
    // Same UID alone is insufficient on a multiseat system. Fail closed if
    // neither the POSIX session nor a valid kernel audit login session matches.
    if unsafe { libc::getsid(pid) } != sid && !(login.is_some() && login_session(&proc) == login) {
        return false;
    }
    fs::read_to_string(proc.join("status")).is_ok_and(|s| s.lines().find_map(|l| l.strip_prefix("Uid:"))
        .is_some_and(|uids| {
            let mut ids = uids.split_whitespace();
            (0..4).all(|_| ids.next().and_then(|v| v.parse::<u32>().ok()) == Some(uid))
        }))
}

pub(super) async fn stop_own_gamescope(headless: bool) -> bool {
    if headless || virtual_session() { return false; }
    let (uid, sid) = unsafe { (libc::geteuid(), libc::getsid(0)) };
    if sid < 0 { return false; }
    let login = login_session(Path::new("/proc/self"));
    let Ok(entries) = fs::read_dir("/proc") else { return false; };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|v| v.parse::<libc::pid_t>().ok())
            .filter(|&p| p > 1) else { continue; };
        if !owned_gamescope(pid, uid, sid, login) { continue; }
        // Pin the identity, then recheck it: never signal a recycled numeric PID.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if fd < 0 { continue; }
        let candidate = GamescopePid { pid, fd: unsafe { OwnedFd::from_raw_fd(fd as i32) } };
        if pinned_alive(&candidate) && owned_gamescope(pid, uid, sid, login) {
            candidates.push(candidate);
        }
    }
    let mut signalled = std::collections::HashSet::new();
    graceful_stop_gamescope(&candidates, |p, sig| {
        if pinned_alive(p) && owned_gamescope(p.pid, uid, sid, login) {
            // SAFETY: only this verified process handle, no process group or numeric PID fallback.
            if unsafe { libc::syscall(libc::SYS_pidfd_send_signal, p.fd.as_raw_fd(), sig,
                                    std::ptr::null::<libc::siginfo_t>(), 0u32) } == 0 {
                signalled.insert(p.pid);
            }
        }
    }, pinned_alive, tokio::time::sleep).await;
    // A candidate, failed signal, or pidfd poll error is not a confirmed stop.
    candidates.iter().filter(|p| signalled.contains(&p.pid)).any(|p| {
        let mut poll = libc::pollfd { fd: p.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: this pidfd remains owned and poll references one initialized element.
        (unsafe { libc::poll(&mut poll, 1, 0) }) == 1 && poll.revents & libc::POLLIN != 0
    })
}

pub(super) const POST_SWITCH_DPU_WATCH_SECS: u64 = 15;
const SELF_HEAL_COOLDOWN_SECS: u64 = 7200;
const MAX_SELF_HEALS_PER_WINDOW: usize = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HotSwitchDpuFault { LutSkipped, PipeLutTimeout, Encoder35, CommitTimeout }

fn classify_hot_switch_dpu_fault(line: &str) -> Option<HotSwitchDpuFault> {
    let lower = line.to_ascii_lowercase();
    let words: Vec<_> = lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|s| !s.is_empty()).collect();
    let phrase = |v: &[&str]| words.windows(v.len()).any(|w| w == v);
    if phrase(&["lut", "load", "skipped"]) { return Some(HotSwitchDpuFault::LutSkipped); }
    if phrase(&["pipe", "lut", "load", "timed", "out"]) { return Some(HotSwitchDpuFault::PipeLutTimeout); }
    if phrase(&["wait", "for", "commit", "done", "returned", "-110"]) {
        return Some(HotSwitchDpuFault::CommitTimeout);
    }
    if words.contains(&"enc35") {
        let fault = words.iter().enumerate().any(|(i, &word)| {
            let kind = matches!(word, "error" | "errors" | "fault" | "faults" | "failed" | "failure"
                | "timeout" | "timeouts" | "underrun")
                || (word == "timed" && words.get(i+1) == Some(&"out"));
            let previous = i.checked_sub(1).and_then(|j| words.get(j)).copied();
            kind && !matches!(previous, Some("0" | "no" | "zero"))
                && words.get(i+1) != Some(&"0")
        });
        if fault { return Some(HotSwitchDpuFault::Encoder35); }
    }
    None
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum HealDecision {
    NoFault, OutsideWindow, TriggerOnce, RateLimited { remaining_secs: u64 },
}

fn evaluate_self_heal(fault: Option<HotSwitchDpuFault>, elapsed: Duration, now: u64,
                      last: Option<u64>) -> HealDecision {
    const { assert!(MAX_SELF_HEALS_PER_WINDOW == 1); }
    if fault.is_none() { return HealDecision::NoFault; }
    if elapsed > Duration::from_secs(POST_SWITCH_DPU_WATCH_SECS) { return HealDecision::OutsideWindow; }
    if let Some(last) = last {
        let next = last.saturating_add(SELF_HEAL_COOLDOWN_SECS);
        if now < next || now < last {
            return HealDecision::RateLimited { remaining_secs: next.saturating_sub(now) };
        }
    }
    HealDecision::TriggerOnce
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct DpuSelfHealGuard { last_heal_epoch: u64 }

fn denied() -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, "untrusted DPU guard path") }

/// Traverse by open directory descriptor, never by an unchecked mutable parent.
fn open_state_dir(path: &Path) -> io::Result<fs::File> {
    use std::path::Component;
    if !path.is_absolute() { return Err(denied()); }
    let open_dir = |p: &Path| OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(p);
    let uid = unsafe { libc::geteuid() };
    let mut dir = open_dir(Path::new("/"))?;
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) || components.peek().is_none() { return Err(denied()); }
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else { return Err(denied()); };
        let entry = Path::new("/proc/self/fd").join(dir.as_raw_fd().to_string()).join(name);
        let next = match open_dir(&entry) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::DirBuilder::new().mode(0o700).create(&entry) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                open_dir(&entry)?
            }
            other => other?,
        };
        let meta = next.metadata()?;
        let final_dir = components.peek().is_none();
        let root_sticky = !final_dir && meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        if !(meta.uid() == uid || (!final_dir && meta.uid() == 0))
            || (meta.mode() & 0o022 != 0 && !root_sticky) { return Err(denied()); }
        dir = next;
    }
    Ok(dir)
}

impl DpuSelfHealGuard {
    fn reserve_in(dir_path: &Path, fault: HotSwitchDpuFault, elapsed: Duration, now: u64)
        -> io::Result<HealDecision> {
        let dir = open_state_dir(dir_path)?;
        // Serialize the whole read/decide/rename transaction across supervisors.
        if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let pinned = Path::new("/proc/self/fd").join(dir.as_raw_fd().to_string());
        let record = pinned.join("dpu-self-heal-guard.json");
        let existing = match OpenOptions::new().read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&record) {
            Ok(f) => {
                let m = f.metadata()?;
                if !m.is_file() || m.nlink() != 1 || m.uid() != unsafe { libc::geteuid() }
                    || m.mode() & 0o022 != 0 || m.len() > 4096 { return Err(denied()); }
                let mut bytes = Vec::new();
                f.take(4097).read_to_end(&mut bytes)?;
                if bytes.len() > 4096 { return Err(denied()); }
                Some(serde_json::from_slice::<Self>(&bytes).map_err(io::Error::other)?.last_heal_epoch)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let decision = evaluate_self_heal(Some(fault), elapsed, now, existing);
        if decision == HealDecision::TriggerOnce {
            let mut tmp = tempfile::NamedTempFile::new_in(&pinned)?;
            serde_json::to_writer(tmp.as_file_mut(), &Self { last_heal_epoch: now }).map_err(io::Error::other)?;
            tmp.as_file_mut().flush()?;
            tmp.as_file().sync_all()?;
            tmp.persist(&record).map_err(|e| e.error)?;
            dir.sync_all()?;
        }
        Ok(decision)
    }
}

pub(super) fn reserve_dpu_self_heal(fault: HotSwitchDpuFault, elapsed: Duration) -> io::Result<HealDecision> {
    if virtual_session() { return Err(denied()); }
    let home = std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|s| !s.is_empty()).map(|p| PathBuf::from(p).join(".local/state")))
        .ok_or_else(denied)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?;
    DpuSelfHealGuard::reserve_in(&home.join("aurora-odin"), fault, elapsed, now.as_secs())
}

/// Only an observed takeover follows new records. If readiness already used
/// that window, still scan early modeset records once instead of sleeping.
#[derive(Debug, PartialEq, Eq)]
enum PreclientJournal { Snapshot, Follow(Duration) }

impl PreclientJournal {
    fn plan(stopped_gamescope: bool, stale_kms: bool, elapsed: Duration) -> Self {
        let remaining = Duration::from_secs(2).saturating_sub(elapsed);
        if (stopped_gamescope || stale_kms) && !remaining.is_zero() {
            Self::Follow(remaining)
        } else {
            Self::Snapshot
        }
    }

    fn budget(&self) -> Duration {
        match self { Self::Snapshot => Duration::from_secs(1), Self::Follow(left) => *left }
    }

    fn args<'a>(&self, since: &'a str) -> Vec<&'a str> {
        let mut args = vec!["-k", "-b", "--since", since, "--lines=all", "--no-pager", "--quiet", "-o", "cat"];
        if matches!(self, Self::Follow(_)) { args.push("--follow"); }
        args
    }
}

/// Both queries start at compositor launch, not at the later GET_OUTPUTS receipt.
pub(super) async fn watch_hot_switch_dpu_fault(
    launch_since: std::time::SystemTime, launch_at: std::time::Instant,
    stopped_gamescope: bool, stale_kms: bool,
) -> Option<(HotSwitchDpuFault, Duration)> {
    use tokio::io::AsyncReadExt;
    if virtual_session() { return None; }
    let epoch = launch_since.duration_since(std::time::UNIX_EPOCH).ok()?;
    let since = format!("@{}.{:06}", epoch.as_secs(), epoch.subsec_micros());
    let plan = PreclientJournal::plan(stopped_gamescope, stale_kms, launch_at.elapsed());
    let found = tokio::time::timeout(plan.budget(), async {
        let mut child = tokio::process::Command::new("/usr/bin/journalctl")
            .args(plan.args(&since))
            .env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped())
            .kill_on_drop(true).spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let mut chunk = [0u8; 2048];
        let mut line = Vec::new();
        let mut oversized = false;
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 { return None; }
            for &byte in &chunk[..n] {
                if byte == b'\n' {
                    if !oversized && let Some(fault) = classify_hot_switch_dpu_fault(&String::from_utf8_lossy(&line)) {
                        return Some((fault, launch_at.elapsed()));
                    }
                    line.clear();
                    oversized = false;
                } else if line.len() < 8192 { line.push(byte); }
                else { oversized = true; }
            }
        }
    }).await;
    found.ok().flatten()
}

fn is_stale_rotation(rotation: u64) -> bool {
    rotation != 0 && rotation != DRM_MODE_ROTATE_0
}

fn is_stale_color_pipeline(pipeline: u64) -> bool {
    pipeline != 0
}

fn format_rotation(mask: u64) -> String {
    let mut parts = Vec::new();
    for (bit, name) in [
        (DRM_MODE_ROTATE_0, "rotate-0"),
        (DRM_MODE_ROTATE_90, "rotate-90"),
        (DRM_MODE_ROTATE_180, "rotate-180"),
        (DRM_MODE_ROTATE_270, "rotate-270"),
        (DRM_MODE_REFLECT_X, "reflect-x"),
        (DRM_MODE_REFLECT_Y, "reflect-y"),
    ] {
        if mask & bit != 0 {
            parts.push(name);
        }
    }
    let known = DRM_MODE_ROTATE_0
        | DRM_MODE_ROTATE_90
        | DRM_MODE_ROTATE_180
        | DRM_MODE_ROTATE_270
        | DRM_MODE_REFLECT_X
        | DRM_MODE_REFLECT_Y;
    let unknown = mask & !known;
    if parts.is_empty() {
        format!("0x{mask:x}")
    } else if unknown != 0 {
        format!("{}+0x{unknown:x}(0x{mask:x})", parts.join("|"))
    } else {
        format!("{}(0x{mask:x})", parts.join("|"))
    }
}

fn prop_name_from_bytes(raw: &[u8; DRM_PROP_NAME_LEN]) -> Option<&str> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    std::str::from_utf8(&raw[..end]).ok().filter(|s| !s.is_empty())
}

fn is_card_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn dsi1_card(connector: &str) -> Option<&str> {
    connector.strip_suffix("-DSI-1").filter(|name| is_card_name(name))
}

fn discover_cards(sys_drm: &Path, dev_dri: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(sys_drm) else {
        return Vec::new();
    };
    let mut found: Vec<(bool, u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_card_name(name) {
            continue;
        }
        let dev_node = dev_dri.join(name);
        if fs::metadata(&dev_node).is_err() {
            continue;
        }
        let is_msm_dpu = fs::read_link(entry.path().join("device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n == OsStr::new("msm_dpu")))
            .unwrap_or(false);
        let card_num = name
            .strip_prefix("card")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX);
        found.push((is_msm_dpu, card_num, dev_node));
    }
    found.sort_by_key(|(is_msm_dpu, num, _)| (!*is_msm_dpu, *num));
    found.into_iter().map(|(_, _, path)| path).collect()
}

fn drm_ioctl<T>(fd: RawFd, request: libc::Ioctl, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `fd` is a valid open DRM file descriptor and `arg` matches
        // the Linux DRM UAPI struct layout for `request`.
        let ret = unsafe { libc::ioctl(fd, request, arg as *mut T) };
        if ret == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn set_client_cap(fd: RawFd, capability: u64, value: u64) -> io::Result<()> {
    let mut cap = DrmSetClientCap { capability, value };
    drm_ioctl(fd, DRM_IOCTL_SET_CLIENT_CAP, &mut cap)
}

fn get_plane_ids(fd: RawFd) -> io::Result<Vec<u32>> {
    let mut probe = DrmModeGetPlaneRes {
        plane_id_ptr: 0,
        count_planes: 0,
        _pad: 0,
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut probe)?;
    let count = (probe.count_planes as usize).min(MAX_PLANES);
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![0u32; count];
    let mut req = DrmModeGetPlaneRes {
        plane_id_ptr: ids.as_mut_ptr() as u64,
        count_planes: count as u32,
        _pad: 0,
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut req)?;
    ids.truncate((req.count_planes as usize).min(count));
    Ok(ids)
}

fn get_property_name(fd: RawFd, prop_id: u32) -> io::Result<String> {
    let mut prop = DrmModeGetProperty {
        values_ptr: 0,
        enum_blob_ptr: 0,
        prop_id,
        flags: 0,
        name: [0; DRM_PROP_NAME_LEN],
        count_values: 0,
        count_enum_blobs: 0,
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &mut prop)?;
    Ok(prop_name_from_bytes(&prop.name).unwrap_or_default().to_owned())
}

fn read_plane_snapshot(
    fd: RawFd,
    plane_id: u32,
    prop_names: &mut HashMap<u32, String>,
) -> io::Result<PlaneSnapshot> {
    let mut probe = DrmModeObjGetProperties {
        props_ptr: 0,
        prop_values_ptr: 0,
        count_props: 0,
        obj_id: plane_id,
        obj_type: DRM_MODE_OBJECT_PLANE,
        _pad: 0,
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut probe)?;
    let count = (probe.count_props as usize).min(MAX_PROPS);
    if count == 0 {
        return Ok(PlaneSnapshot {
            id: plane_id,
            kind: None,
            crtc_id: None,
            rotation: None,
            color_pipeline: None,
        });
    }
    let mut prop_ids = vec![0u32; count];
    let mut prop_values = vec![0u64; count];
    let mut req = DrmModeObjGetProperties {
        props_ptr: prop_ids.as_mut_ptr() as u64,
        prop_values_ptr: prop_values.as_mut_ptr() as u64,
        count_props: count as u32,
        obj_id: plane_id,
        obj_type: DRM_MODE_OBJECT_PLANE,
        _pad: 0,
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut req)?;
    let filled = (req.count_props as usize).min(count);

    let mut snapshot = PlaneSnapshot {
        id: plane_id,
        kind: None,
        crtc_id: None,
        rotation: None,
        color_pipeline: None,
    };
    for (&prop_id, &value) in prop_ids[..filled].iter().zip(&prop_values[..filled]) {
        let name = prop_names
            .entry(prop_id)
            .or_insert_with(|| get_property_name(fd, prop_id).unwrap_or_default())
            .as_str();
        match name {
            "type" => snapshot.kind = Some(PlaneKind::from_drm(value)),
            "CRTC_ID" => snapshot.crtc_id = Some(value),
            "rotation" => snapshot.rotation = Some(value),
            "COLOR_PIPELINE" => snapshot.color_pipeline = Some(value),
            _ => {}
        }
    }
    Ok(snapshot)
}

fn read_planes(fd: RawFd) -> io::Result<Vec<PlaneSnapshot>> {
    // Request universal planes, atomic properties, and (when supported by the
    // kernel) COLOR_PIPELINE visibility on this temporary read-only fd only.
    let _ = set_client_cap(fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1);
    let _ = set_client_cap(fd, DRM_CLIENT_CAP_ATOMIC, 1);
    let _ = set_client_cap(fd, DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE, 1);

    let plane_ids = get_plane_ids(fd)?;
    let mut prop_names = HashMap::new();
    let mut snapshots = Vec::with_capacity(plane_ids.len());
    for plane_id in plane_ids {
        if let Ok(snapshot) = read_plane_snapshot(fd, plane_id, &mut prop_names) {
            snapshots.push(snapshot);
        }
    }
    Ok(snapshots)
}

// Linux drm_ioctl.c requires DRM_MASTER for LIST_LESSEES. A zero capacity
// requests only a count. Never create a lease or set/drop master explicitly.
fn require_unleased_master(query: impl FnOnce(&mut DrmModeListLessees) -> io::Result<()>) -> io::Result<()> {
    let mut list = DrmModeListLessees::default();
    query(&mut list)?;
    if list.count_lessees != 0 {
        return Err(io::Error::other("active display lease on the DSI primary"));
    }
    Ok(())
}

fn probe_card(card: &Path, require_master: bool) -> io::Result<Option<ProbeReport>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(card)?;
    if require_master {
        require_unleased_master(|list| drm_ioctl(file.as_raw_fd(), DRM_IOCTL_MODE_LIST_LESSEES, list))?;
    }
    let planes = read_planes(file.as_raw_fd())?;
    // Close the DRM node before returning so any implicit DRM master grant is
    // released prior to spawning Sway.
    drop(file);
    if planes.is_empty() {
        return Ok(None);
    }
    Ok(Some(ProbeReport::from_snapshots(card.to_path_buf(), &planes)))
}

fn probe_system_kms(single_attempt: bool) -> io::Result<Option<ProbeReport>> {
    if single_attempt {
        // Never infer ownership from a different GPU, a clean plane snapshot,
        // or a generic, possibly unprivileged client holding the node open.
        let mut primary = None;
        for entry in fs::read_dir("/sys/class/drm")? {
            let name = entry?.file_name();
            if let Some(card) = name.to_str().and_then(dsi1_card)
                && primary.replace(Path::new("/dev/dri").join(card)).is_some()
            {
                return Err(io::Error::other("ambiguous DSI primary device"));
            }
        }
        let card = primary.ok_or_else(|| io::Error::other("missing DSI primary device"))?;
        return probe_card(&card, true);
    }
    for card in discover_cards(Path::new("/sys/class/drm"), Path::new("/dev/dri")) {
        if let Ok(Some(report)) = probe_card(&card, false) {
            return Ok(Some(report));
        }
    }
    Ok(None)
}

/// The KMS advisory is distinct from connector readiness. In particular,
/// never try to clear a stale color pipeline or toggle a sleeping panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrelaunchKms {
    Unavailable,
    Clean,
    StaleRotation,
    StaleColorPipeline,
}

#[derive(Debug)]
pub(super) struct PrelaunchDrmReport {
    pub(super) panel_modes_ready: bool,
    pub(super) kms: PrelaunchKms,
}

impl PrelaunchDrmReport {
    pub(super) fn has_stale_kms(&self) -> bool {
        matches!(self.kms, PrelaunchKms::StaleRotation | PrelaunchKms::StaleColorPipeline)
    }
}

fn panel_has_modes(sys_drm: &Path) -> bool {
    let Ok(entries) = fs::read_dir(sys_drm) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().and_then(dsi1_card).is_none() {
            continue;
        }
        let path = entry.path();
        let Ok(status) = fs::read_to_string(path.join("status")) else {
            continue;
        };
        if status.trim() == "connected"
            && fs::read_to_string(path.join("modes"))
                .is_ok_and(|modes| modes.lines().any(|line| !line.trim().is_empty()))
        {
            return true;
        }
    }
    false
}

async fn wait_for_panel_modes(sys_drm: &Path, budget: Duration) -> bool {
    tokio::time::timeout(budget, async {
        loop {
            let sys_drm = sys_drm.to_owned();
            if tokio::task::spawn_blocking(move || panel_has_modes(&sys_drm)).await.unwrap_or(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

/// Cancellable, strictly read-only relogin preflight. A missing DSI connector
/// is advisory (docked operation is valid); GET_OUTPUTS is the launch gate.
pub(super) async fn wait_for_panel_ready(caps: WlrootsResetCaps, single_attempt: bool) -> io::Result<PrelaunchDrmReport> {
    if virtual_session() {
        if single_attempt {
            return Err(io::Error::other("no physical seat for single Sway attempt"));
        }
        return Ok(PrelaunchDrmReport { panel_modes_ready: false, kms: PrelaunchKms::Unavailable });
    }
    let panel_modes_ready =
        wait_for_panel_modes(Path::new("/sys/class/drm"), Duration::from_millis(2500)).await;
    let kms = match probe_system_kms(single_attempt)? {
        Some(report) => {
            for line in report.advisory_messages_for_caps(caps) {
                eprintln!("{line}");
            }
            if report.has_stale_color_pipeline() {
                PrelaunchKms::StaleColorPipeline
            } else if report.has_stale_rotation() {
                PrelaunchKms::StaleRotation
            } else {
                PrelaunchKms::Clean
            }
        }
        None => PrelaunchKms::Unavailable,
    };
    Ok(PrelaunchDrmReport { panel_modes_ready, kms })
}

/// Read-only sysfs snapshot of one DRM connector after suspend/resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectorStatus {
    pub name: String,
    pub status: String,
    pub enabled: Option<String>,
    pub dpms: Option<String>,
}

impl ConnectorStatus {
    pub(crate) fn is_internal_panel(&self) -> bool {
        self.name.contains("-DSI-") || self.name.contains("-eDP-")
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.status == "connected"
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.is_connected()
            && self.enabled.as_deref() != Some("disabled")
            && self.dpms.as_deref().is_none_or(|v| v.eq_ignore_ascii_case("on"))
    }
}

/// Strictly read-only post-wake DRM display status summary.
/// Never writes to sysfs or toggles DPMS (Qualcomm SM8750 `panel-chipone-icna35xx`
/// wedges with `-110` if userland toggles DPMS).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WakeDisplayStatus {
    pub internal_panel: Option<ConnectorStatus>,
    pub external_connected: Vec<ConnectorStatus>,
    pub connectors_checked: usize,
    pub dpms_writes_performed: usize,
}

impl WakeDisplayStatus {
    pub(crate) fn has_ready_output(&self) -> bool {
        self.internal_panel.as_ref().is_some_and(ConnectorStatus::is_ready)
            || self.external_connected.iter().any(ConnectorStatus::is_ready)
    }

    pub(crate) fn advisory_warning(&self) -> Option<String> {
        let panel = self.internal_panel.as_ref()?;
        if panel.is_connected()
            && !panel.is_ready()
            && !self.external_connected.iter().any(ConnectorStatus::is_ready)
        {
            return Some(format!(
                "aurora-sway: post-wake read-only DRM check saw {} connected but not active \
                 (enabled={:?}, dpms={:?}); intentionally skipping DPMS toggle to avoid SM8750 DSI -110 wedge",
                panel.name, panel.enabled, panel.dpms
            ));
        }
        None
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_wake_display_status(sys_drm: &Path) -> WakeDisplayStatus {
    let Ok(entries) = fs::read_dir(sys_drm) else {
        return WakeDisplayStatus::default();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if !name.starts_with("card") || !name.contains('-') || name.contains("-Writeback-") {
                return None;
            }
            Some((name, entry.path()))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = WakeDisplayStatus::default();
    for (name, path) in dirs {
        let Some(status) = read_trimmed(&path.join("status")) else {
            continue;
        };
        let enabled = read_trimmed(&path.join("enabled"));
        let dpms = read_trimmed(&path.join("dpms"));
        out.connectors_checked += 1;
        let snap = ConnectorStatus {
            name,
            status,
            enabled,
            dpms,
        };
        if snap.is_internal_panel() {
            // A stale disconnected card left after DP rebinding must not replace
            // a live DSI-1 panel on another card, irrespective of enumeration order.
            let rank = |p: &ConnectorStatus| (p.is_ready(),p.is_connected(),dsi1_card(&p.name).is_some());
            if out.internal_panel.as_ref().is_none_or(|p|rank(&snap)>rank(p)) {
                out.internal_panel = Some(snap);
            }
        } else if snap.is_connected() {
            out.external_connected.push(snap);
        }
    }
    out
}

/// Read-only post-wake verification of `/sys/class/drm` connector states.
pub(crate) fn read_system_wake_display_status() -> WakeDisplayStatus {
    if virtual_session() { return WakeDisplayStatus::default(); }
    read_wake_display_status(Path::new("/sys/class/drm"))
}

/// Upper bound on stdout bytes read from the read-only `libexec/odin3-planes` helper.
pub(crate) const MAX_PLANES_JSON_BYTES: usize = 64 * 1024;
/// Bounded timeout for one-shot live DRM plane inspection (never blocks QAM UI).
const LIVE_SCANOUT_TIMEOUT: Duration = Duration::from_millis(750);

/// Strictly read-only result of probing live DRM plane state via `libexec/odin3-planes`.
/// Never opens DRM for writing, never claims DRM master, and never toggles DPMS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveScanoutProbe {
    /// Session is running on a headless/virtual output (no physical DRM panel).
    VirtualOutput,
    /// Bounded read-only stdout payload from `libexec/odin3-planes`.
    Snapshot(Vec<u8>),
    /// Helper did not finish within the bounded timeout (child terminated on drop).
    TimedOut,
    /// Helper missing, symlinked, unreadable, oversized, or exited non-zero.
    Unavailable,
}

/// Detect headless/virtual/isolated probe environments where physical DRM probing
/// must be skipped so virtual outputs are clearly reported without touching `/dev/dri`.
pub(crate) fn is_virtual_display_env(
    wayland_session: Option<&str>,
    wlr_backends: Option<&str>,
    isolated_probe: Option<&str>,
) -> bool {
    let nested = |s: &str| ["headless", "wayland", "x11", "virtual", "nested", "probe"]
        .iter().any(|name| s.trim().eq_ignore_ascii_case(name));
    wayland_session.is_some_and(nested)
        // An explicitly selected backend must contain DRM and nothing except
        // DRM/input. Mixed, nested-only, empty or unknown backends fail closed.
        || wlr_backends.is_some_and(|s| {
            !s.split(',').any(|v| v.trim().eq_ignore_ascii_case("drm"))
                || s.split(',').any(|v| !["drm", "libinput"].iter()
                    .any(|name| v.trim().eq_ignore_ascii_case(name)))
        })
        || isolated_probe.is_some_and(|v| v.trim() != "0")
}

/// Shared by the prelaunch, wake, snapshot and feedback paths before host I/O.
pub(crate) fn virtual_session() -> bool {
    // Non-Unicode environment contents cannot identify a physical session.
    let get = |key| std::env::var_os(key).map(|v| v.into_string().unwrap_or_else(|_| "probe".into()));
    let session = get("AURORA_WAYLAND_SESSION");
    let backends = get("WLR_BACKENDS");
    let isolated = get("AURORA_ISOLATED_PROBE");
    ["AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE", "AURORA_BEFORE_MENU_FIXTURE"]
        .iter().any(|key| std::env::var_os(key).is_some())
        || is_virtual_display_env(session.as_deref(), backends.as_deref(), isolated.as_deref())
}

/// Decode one helper NDJSON sample; never guess that the sole controller is the panel.
fn panel_topology(raw: &[&str]) -> Option<(u32, u32, u32, bool)> {
    use serde::Deserialize;
    #[derive(Deserialize)]
    struct Plane {
        plane: u32, crtc: u32, fb: u32, panel_crtc: u32, stable: bool,
        #[serde(rename = "type")] kind: String,
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut panel = None;
    let mut primary = None;
    let mut overlay = false;
    for line in raw {
        let row = serde_json::from_str::<Plane>(line).ok()?;
        if seen.len() >= MAX_PLANES || row.plane == 0 || !seen.insert(row.plane)
            || row.panel_crtc == 0 || panel.is_some_and(|id| id != row.panel_crtc)
            || !row.stable || row.fb == 0 || row.crtc == 0 {
            return None;
        }
        panel = Some(row.panel_crtc);
        if row.crtc == row.panel_crtc {
            match row.kind.as_str() {
                "primary" if primary.is_none() => primary = Some((row.plane, row.fb)),
                "overlay" => overlay = true,
                _ => return None,
            }
        }
    }
    let (plane, fb) = primary?;
    Some((panel?, plane, fb, overlay))
}

const LIVE_SAMPLE_COUNT: usize = 12;

/// Return the last topology only if the helper captured the entire short
/// burst on the same panel/primary. Repeated reads of a static framebuffer
/// are not flips. This is still topology evidence, never wp_presentation.
fn sampled_plane_snapshot(raw: &[u8]) -> Option<Vec<u8>> {
    #[derive(serde::Deserialize)]
    struct Stamp { sample_ts_ns: u64, t_ns: u64 }
    if raw.len() > MAX_PLANES_JSON_BYTES { return None; }
    let mut groups: Vec<(u64, Vec<&str>)> = Vec::new();
    for line in std::str::from_utf8(raw).ok()?.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let Stamp { sample_ts_ns: at, t_ns } = serde_json::from_str::<Stamp>(line).ok()?;
        if at == 0 || t_ns.checked_sub(at)? >= 8_000_000 { return None; }
        if groups.last().is_none_or(|(prev, _)| *prev != at) {
            if groups.len() >= LIVE_SAMPLE_COUNT || groups.last().is_some_and(|(prev, rows)| {
                let end = rows.last().and_then(|s| serde_json::from_str::<Stamp>(s).ok()).map(|s| s.t_ns);
                end.is_none_or(|end| end >= at)
                    || at.checked_sub(*prev).is_none_or(|gap| gap >= 8_000_000)
            }) { return None; }
            groups.push((at, Vec::new()));
        }
        let rows = &mut groups.last_mut()?.1;
        if rows.len() == MAX_PLANES { return None; }
        rows.push(line);
    }
    if groups.len() != LIVE_SAMPLE_COUNT { return None; }
    let mut last = None;
    let mut flips = 0;
    for (_, rows) in &groups {
        let (panel, plane, fb, overlay) = panel_topology(rows)?;
        if let Some((prev_panel, prev_plane, prev_fb, prev_overlay)) = last {
            if (panel, plane, overlay) != (prev_panel, prev_plane, prev_overlay) { return None; }
            if fb != prev_fb { flips += 1; }
        }
        last = Some((panel, plane, fb, overlay));
    }
    // Known overlay composition need not produce flips to remain negative
    // evidence. A primary-only sample needs at least two observed FB changes.
    if !last?.3 && flips < 2 { return None; }
    Some(groups.last()?.1.join("\n").into_bytes())
}

async fn run_planes_helper_bounded(helper: &Path, limit: Duration) -> LiveScanoutProbe {
    use tokio::io::AsyncReadExt;

    let Ok(meta) = fs::symlink_metadata(helper) else {
        return LiveScanoutProbe::Unavailable;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return LiveScanoutProbe::Unavailable;
    }
    let mut cmd = tokio::process::Command::new(helper);
    cmd.args(["--samples", "12", "--interval-ms", "4"]).kill_on_drop(true)
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        return LiveScanoutProbe::Unavailable;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return LiveScanoutProbe::Unavailable;
    };

    let timed = tokio::time::timeout(limit, async {
        let mut buf = Vec::with_capacity(4096);
        let read_res = {
            let mut limited = stdout.take((MAX_PLANES_JSON_BYTES as u64) + 1);
            limited.read_to_end(&mut buf).await
        };
        if read_res.is_err() || buf.len() > MAX_PLANES_JSON_BYTES {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return LiveScanoutProbe::Unavailable;
        }
        match child.wait().await {
            Ok(status) if status.success() => LiveScanoutProbe::Snapshot(buf),
            _ => LiveScanoutProbe::Unavailable,
        }
    })
    .await;

    match timed {
        Ok(outcome) => outcome,
        Err(_) => {
            let _ = child.start_kill();
            LiveScanoutProbe::TimedOut
        }
    }
}

/// Strictly read-only, bounded live DRM plane snapshot probe via `libexec/odin3-planes`.
///
/// - Returns [`LiveScanoutProbe::VirtualOutput`] immediately in headless/virtual/isolated
///   sessions without touching `/dev/dri`.
/// - Zero DRM writes, zero DRM master claims, and zero DPMS toggles.
pub(crate) async fn probe_live_planes_snapshot(virtual_hint: bool) -> LiveScanoutProbe {
    if virtual_hint || virtual_session() {
        return LiveScanoutProbe::VirtualOutput;
    }
    let Some(helper) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("libexec/odin3-planes")))
    else {
        return LiveScanoutProbe::Unavailable;
    };
    match run_planes_helper_bounded(&helper, LIVE_SCANOUT_TIMEOUT).await {
        LiveScanoutProbe::Snapshot(raw) => sampled_plane_snapshot(&raw)
            .map(LiveScanoutProbe::Snapshot).unwrap_or(LiveScanoutProbe::Unavailable),
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn snapshot_requires_an_explicit_stable_panel_not_a_lone_external_crtc() {
        use serde_json::json;
        let row = json!({"plane":1,"crtc":2,"fb":3,"panel_crtc":2,"stable":true,"type":"primary"});
        let topology = |rows: &[serde_json::Value]| {
            let rows = rows.iter().map(ToString::to_string).collect::<Vec<_>>();
            super::panel_topology(&rows.iter().map(String::as_str).collect::<Vec<_>>())
        };
        assert_eq!(topology(std::slice::from_ref(&row)), Some((2, 1, 3, false)));
        for (key, value) in [("panel_crtc", json!(0)), ("crtc", json!(7)),
            ("stable", json!(false)), ("type", json!("cursor")), ("fb", json!(0))] {
            let mut bad = row.clone();
            bad[key] = value;
            assert!(topology(&[bad]).is_none());
        }
        assert!(topology(&[row.clone(), row.clone()]).is_none());
        let mut cursor = row.clone();
        cursor["type"] = json!("cursor");
        cursor["plane"] = json!(9);
        assert!(topology(&[row.clone(), cursor]).is_none());

        let burst = |moving: bool, count: u64| (0..count).map(|i| {
            let start = (i + 1) * 4_000_000;
            let mut r = row.clone();
            r["sample_ts_ns"] = json!(start);
            r["t_ns"] = json!(start + 1_000);
            r["fb"] = json!(if moving { 3 + (i / 3) % 2 } else { 3 });
            r.to_string()
        }).collect::<Vec<_>>().join("\n");
        assert!(super::sampled_plane_snapshot(burst(true, 12).as_bytes()).is_some());
        assert!(super::sampled_plane_snapshot(burst(false, 12).as_bytes()).is_none());
        assert!(super::sampled_plane_snapshot(burst(true, 11).as_bytes()).is_none());
    }

    use super::*;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn gamescope_term_and_bounded_kill_use_only_the_snapshot() {
        use std::cell::{Cell, RefCell};
        for (dies_at, expected, expected_waits) in [
            (2, vec![libc::SIGTERM], 2),
            (30, vec![libc::SIGTERM], 30),
            (100, vec![libc::SIGTERM, libc::SIGKILL], 31),
        ] {
            let ticks = Cell::new(0);
            let sent = RefCell::new(Vec::new());
            graceful_stop_gamescope(&[8, 17], |&pid, sig| {
                assert_eq!(pid, 17);
                sent.borrow_mut().push(sig);
            }, |&pid| pid == 17 && ticks.get() < dies_at, |step| {
                assert_eq!(step, Duration::from_millis(100));
                ticks.set(ticks.get() + 1);
                std::future::ready(())
            }).await;
            assert_eq!(*sent.borrow(), expected);
            assert_eq!(ticks.get(), expected_waits);
        }
    }

    #[test]
    fn reset_caps_are_read_only_and_fail_closed_on_links_or_oversize() {
        use WlrootsResetCaps::*;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("libwlroots-0.20.so");
        assert_eq!(detect_wlroots_caps(&p), Stock);
        fs::write(&p, b"ordinary image").unwrap();
        assert_eq!(detect_wlroots_caps(&p), Stock);
        fs::write(&p, b"\0WLR_ODIN_SCANOUT_ROTATION\0").unwrap();
        assert_eq!(detect_wlroots_caps(&p), PatchedRotationOnly);
        fs::write(&p, b"\0odin_color_pipeline_reset_v2\0WLR_ODIN_SCANOUT_ROTATION\0").unwrap();
        assert_eq!(detect_wlroots_caps(&p), PatchedColorPipelineReset);
        let link = dir.path().join("linked"); symlink(&p, &link).unwrap();
        assert_eq!(detect_wlroots_caps(&link), Stock);
        OpenOptions::new().write(true).open(&p).unwrap().set_len(16 * 1024 * 1024 + 1).unwrap();
        assert_eq!(detect_wlroots_caps(&p), Stock);
        let report = ProbeReport::from_snapshots("card0".into(), &[PlaneSnapshot {
            id: 42, kind: None, crtc_id: None, rotation: Some(8), color_pipeline: Some(9),
        }]);
        for (caps, expected) in [(Stock, "stock"), (PatchedRotationOnly, "rotation-only"),
                                 (PatchedColorPipelineReset, "reset v2")] {
            assert!(report.advisory_messages_for_caps(caps)[1].contains(expected));
        }
    }

    #[test]
    fn clean_boot_takes_one_snapshot_without_following() {
        let plan = PreclientJournal::plan(false, false, Duration::from_millis(250));
        assert_eq!(plan, PreclientJournal::Snapshot);
        assert_eq!(plan.budget(), Duration::from_secs(1));
        let args = plan.args("@123.654321");
        assert!(args.windows(4).any(|v| v == ["-k", "-b", "--since", "@123.654321"]));
        assert!(!args.contains(&"--follow"));
    }

    #[test]
    fn takeover_or_either_stale_property_uses_only_remaining_window() {
        for (kms, stale) in [(PrelaunchKms::Clean,false), (PrelaunchKms::Unavailable,false),
                (PrelaunchKms::StaleRotation,true), (PrelaunchKms::StaleColorPipeline,true)] {
            let report = PrelaunchDrmReport { panel_modes_ready: true, kms };
            assert_eq!(report.has_stale_kms(), stale);
            for stopped in [false, true] {
                let plan = PreclientJournal::plan(stopped, report.has_stale_kms(), Duration::from_millis(700));
                assert_eq!(plan.args("@123.456").contains(&"--follow"), stopped || stale);
                if stopped || stale {
                    assert_eq!(plan.budget(), Duration::from_millis(1300));
                    assert_eq!(PreclientJournal::plan(stopped, stale, Duration::from_secs(2)), PreclientJournal::Snapshot);
                }
            }
        }
    }

    #[test]
    fn hot_switch_signatures_exclude_benign_encoder_and_zero_counters() {
        use HotSwitchDpuFault::*;
        for (text, fault) in [
            ("LUT load skipped", LutSkipped), ("pipe LUT load timed out", PipeLutTimeout),
            ("msm_dpu enc35 crtc257 fault", Encoder35), ("[drm] ERROR: enc35", Encoder35),
            ("wait for commit done returned -110", CommitTimeout),
        ] {
            assert_eq!(classify_hot_switch_dpu_fault(text), Some(fault), "{text}");
        }
        for text in ["LUT load complete", "pipe LUT loaded", "enc35 crtc257 ready",
                     "dpu enc35 0 errors", "dpu enc35 errors=0", "error enc350",
                     "wait for commit done returned -1100", "wait for commit done returned 0"] {
            assert_eq!(classify_hot_switch_dpu_fault(text), None, "{text}");
        }
    }

    #[test]
    fn dpu_guard_window_and_backward_clock_fail_closed() {
        use HealDecision::*;
        let fault = Some(HotSwitchDpuFault::LutSkipped);
        let end = Duration::from_secs(15);
        assert_eq!(evaluate_self_heal(None, end, 10, None), NoFault);
        assert_eq!(evaluate_self_heal(fault, end, 10, None), TriggerOnce);
        assert_eq!(evaluate_self_heal(fault, end + Duration::from_nanos(1), 10, None), OutsideWindow);
        assert_eq!(evaluate_self_heal(fault, end, 7209, Some(10)), RateLimited { remaining_secs: 1 });
        assert_eq!(evaluate_self_heal(fault, end, 7210, Some(10)), TriggerOnce);
        assert_eq!(evaluate_self_heal(fault, end, 5, Some(10)), RateLimited { remaining_secs: 7205 });
    }

    #[test]
    fn persisted_dpu_guard_rejects_reuse_links_bad_mode_and_invalid_json() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("aurora-odin");
        let reserve = |now| DpuSelfHealGuard::reserve_in(&dir, HotSwitchDpuFault::Encoder35, Duration::ZERO, now);
        assert_eq!(reserve(100).unwrap(), HealDecision::TriggerOnce);
        assert_eq!(reserve(101).unwrap(), HealDecision::RateLimited { remaining_secs: 7199 });
        let p = dir.join("dpu-self-heal-guard.json");
        assert_eq!(p.metadata().unwrap().mode() & 0o077, 0);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(reserve(7300).is_err());
        fs::remove_file(&p).unwrap(); symlink(tmp.path().join("missing"), &p).unwrap();
        assert!(reserve(7300).is_err());
        fs::remove_file(&p).unwrap(); fs::write(&p, b"bad").unwrap();
        assert!(reserve(7300).is_err());
    }

    #[test]
    fn drm_uapi_layouts_and_ioctl_numbers_match_linux_abi() {
        assert_eq!(std::mem::size_of::<DrmModeListLessees>(), 16);
        assert_eq!(DRM_IOCTL_MODE_LIST_LESSEES as u32, 0xc010_64c7);
        assert_eq!(std::mem::size_of::<DrmSetClientCap>(), 16);
        assert_eq!(std::mem::size_of::<DrmModeGetPlaneRes>(), 16);
        assert_eq!(std::mem::size_of::<DrmModeObjGetProperties>(), 32);
        assert_eq!(std::mem::size_of::<DrmModeGetProperty>(), 64);

        assert_eq!(DRM_IOCTL_SET_CLIENT_CAP as u32, 0x4010_640d);
        assert_eq!(DRM_IOCTL_MODE_GETPROPERTY as u32, 0xc040_64aa);
        assert_eq!(DRM_IOCTL_MODE_GETPLANERESOURCES as u32, 0xc010_64b5);
        assert_eq!(DRM_IOCTL_MODE_OBJ_GETPROPERTIES as u32, 0xc020_64b9);
    }

    #[test]
    fn single_attempt_rejects_unknown_master_and_existing_leases() {
        require_unleased_master(|list| {
            assert_eq!((list.count_lessees, list.pad, list.lessees_ptr), (0, 0, 0));
            Ok(())
        }).unwrap();
        for errno in [libc::EACCES, libc::ENOTTY, libc::EOPNOTSUPP] {
            let err = require_unleased_master(|_| Err(io::Error::from_raw_os_error(errno))).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(errno));
        }
        assert!(require_unleased_master(|list| {
            list.count_lessees = 1;
            Ok(())
        }).is_err());
    }

    #[test]
    fn stale_rotation_and_color_pipeline_detection_rules() {
        assert!(!is_stale_rotation(0));
        assert!(!is_stale_rotation(DRM_MODE_ROTATE_0));
        for stale in [
            DRM_MODE_ROTATE_90,
            DRM_MODE_ROTATE_180,
            DRM_MODE_ROTATE_270,
            DRM_MODE_REFLECT_X,
            DRM_MODE_ROTATE_0 | DRM_MODE_REFLECT_Y,
        ] {
            assert!(is_stale_rotation(stale), "expected rotation 0x{stale:x} to be stale");
        }

        assert!(!is_stale_color_pipeline(0));
        assert!(is_stale_color_pipeline(1));
        assert!(is_stale_color_pipeline(71));

        assert_eq!(format_rotation(DRM_MODE_ROTATE_270), "rotate-270(0x8)");
        assert_eq!(
            format_rotation(DRM_MODE_ROTATE_90 | DRM_MODE_REFLECT_X),
            "rotate-90|reflect-x(0x12)"
        );
        assert_eq!(format_rotation(0x100), "0x100");
        assert_eq!(format_rotation(DRM_MODE_ROTATE_270 | 0x100), "rotate-270+0x100(0x108)");
    }

    #[test]
    fn clean_planes_emit_no_advisory_messages() {
        let report = ProbeReport::from_snapshots(
            PathBuf::from("/dev/dri/card1"),
            &[
                PlaneSnapshot {
                    id: 42,
                    kind: Some(PlaneKind::Primary),
                    crtc_id: Some(118),
                    rotation: Some(DRM_MODE_ROTATE_0),
                    color_pipeline: Some(0),
                },
                PlaneSnapshot {
                    id: 48,
                    kind: Some(PlaneKind::Overlay),
                    crtc_id: Some(0),
                    rotation: Some(DRM_MODE_ROTATE_0),
                    color_pipeline: None,
                },
                PlaneSnapshot {
                    id: 54,
                    kind: Some(PlaneKind::Cursor),
                    crtc_id: None,
                    rotation: None,
                    color_pipeline: None,
                },
            ],
        );
        assert!(report.stale.is_empty());
        assert!(!report.has_stale_rotation());
        assert!(!report.has_stale_color_pipeline());
        assert!(report.advisory_messages(true).is_empty());
        assert!(report.advisory_messages(false).is_empty());
    }

    #[test]
    fn stale_gamescope_takeover_emits_rotation_and_color_pipeline_safeguard() {
        let report = ProbeReport::from_snapshots(
            PathBuf::from("/dev/dri/card1"),
            &[
                PlaneSnapshot {
                    id: 42,
                    kind: Some(PlaneKind::Primary),
                    crtc_id: Some(118),
                    rotation: Some(DRM_MODE_ROTATE_270),
                    color_pipeline: Some(71),
                },
                PlaneSnapshot {
                    id: 48,
                    kind: Some(PlaneKind::Overlay),
                    crtc_id: Some(0),
                    rotation: Some(DRM_MODE_ROTATE_0),
                    color_pipeline: Some(0),
                },
            ],
        );
        assert_eq!(report.planes_checked, 2);
        assert_eq!(report.stale.len(), 1);
        assert!(report.has_stale_rotation());
        assert!(report.has_stale_color_pipeline());

        let lines = report.advisory_messages(true);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("/dev/dri/card1"));
        assert!(lines[0].contains("1/2 planes"));
        assert!(lines[0].contains("plane 42 (primary, crtc=118)"));
        assert!(lines[0].contains("rotation=rotate-270(0x8)"));
        assert!(lines[0].contains("COLOR_PIPELINE=71"));
        assert!(lines[1].contains("COLOR_PIPELINE != 0"));
        assert!(lines[1].contains("clean boot"));
        assert!(lines[1].contains("Gamescope"));
    }

    #[test]
    fn stale_rotation_only_distinguishes_patched_and_stock_wlroots() {
        let report = ProbeReport::from_snapshots(
            PathBuf::from("/dev/dri/card1"),
            &[PlaneSnapshot {
                id: 42,
                kind: Some(PlaneKind::Primary),
                crtc_id: Some(0),
                rotation: Some(DRM_MODE_ROTATE_270),
                color_pipeline: Some(0),
            }],
        );
        assert!(report.has_stale_rotation());
        assert!(!report.has_stale_color_pipeline());

        let patched = report.advisory_messages(true);
        assert_eq!(patched.len(), 2);
        assert!(patched[0].contains("plane 42 (primary): rotation=rotate-270(0x8)"));
        assert!(!patched[0].contains("crtc=0"));
        assert!(patched[1].contains("DRM_MODE_ROTATE_0"));
        assert!(patched[1].contains("clean boot"));

        let stock = report.advisory_messages(false);
        assert_eq!(stock.len(), 2);
        assert!(stock[1].contains("stock wlroots (--stock)"));
        assert!(stock[1].contains("clean boot"));
    }

    #[test]
    fn discover_cards_prioritizes_msm_dpu_and_ignores_connectors() {
        let tmp = tempfile::tempdir().unwrap();
        let sys_drm = tmp.path().join("sys");
        let dev_dri = tmp.path().join("dev");
        for dir in [
            "card0/device",
            "card1/device",
            "card2/device",
            "card1-DSI-1",
            "renderD128",
        ] {
            fs::create_dir_all(sys_drm.join(dir)).unwrap();
        }
        fs::create_dir_all(&dev_dri).unwrap();
        fs::write(dev_dri.join("card0"), b"").unwrap();
        fs::write(dev_dri.join("card1"), b"").unwrap();
        // Deliberately omit dev_dri/card2 to verify missing nodes are skipped.
        symlink("/sys/bus/platform/drivers/msm_dpu", sys_drm.join("card1/device/driver")).unwrap();
        symlink("/sys/bus/platform/drivers/simpledrm", sys_drm.join("card0/device/driver")).unwrap();

        let cards = discover_cards(&sys_drm, &dev_dri);
        assert_eq!(cards, vec![dev_dri.join("card1"), dev_dri.join("card0")]);
        assert!(discover_cards(&tmp.path().join("missing"), &dev_dri).is_empty());
    }

    #[test]
    fn prop_name_decoding_handles_nul_termination_and_full_buffers() {
        let mut buf = [0u8; DRM_PROP_NAME_LEN];
        buf[..8].copy_from_slice(b"rotation");
        assert_eq!(prop_name_from_bytes(&buf), Some("rotation"));

        assert_eq!(prop_name_from_bytes(&[0u8; DRM_PROP_NAME_LEN]), None);

        let full = [b'A'; DRM_PROP_NAME_LEN];
        assert_eq!(prop_name_from_bytes(&full), Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));

        let mut invalid = [0u8; DRM_PROP_NAME_LEN];
        invalid[0] = 0xff;
        assert_eq!(prop_name_from_bytes(&invalid), None);
    }

    #[tokio::test]
    async fn a05_02_waits_for_connected_dsi_modes_without_writing_dpms() {
        let tmp = tempfile::tempdir().unwrap();
        let panel = tmp.path().join("card7-DSI-1");
        fs::create_dir(&panel).unwrap();
        fs::write(panel.join("status"), "connected").unwrap();
        fs::write(panel.join("modes"), "").unwrap();
        fs::write(panel.join("dpms"), "Off").unwrap();
        assert!(!wait_for_panel_modes(tmp.path(), Duration::from_millis(5)).await);
        let (ready, ()) = tokio::join!(
            wait_for_panel_modes(tmp.path(), Duration::from_secs(2)),
            async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                fs::write(panel.join("modes"), "1080x1920").unwrap();
            }
        );
        assert!(ready);
        fs::write(panel.join("status"), "disconnected").unwrap();
        assert!(!panel_has_modes(tmp.path()));
        assert_eq!(fs::read_to_string(panel.join("dpms")).unwrap(), "Off");
    }

    #[test]
    fn rebinding_does_not_replace_live_panel_with_stale_duplicate() {
        let tmp=tempfile::tempdir().unwrap();
        for (card,status) in [("card2-DSI-1","connected"),("card8-DSI-1","disconnected")] {
            let p=tmp.path().join(card); fs::create_dir(&p).unwrap();
            fs::write(p.join("status"),status).unwrap();
        }
        let report=read_wake_display_status(tmp.path());
        assert_eq!(report.internal_panel.unwrap().name,"card2-DSI-1");
        assert_eq!(report.dpms_writes_performed,0);
        assert!(dsi1_card("not-card7-DSI-1").is_none());
    }

    #[test]
    fn post_wake_drm_status_is_strictly_readonly_and_never_toggles_dpms() {
        let tmp = tempfile::tempdir().unwrap();
        let sys_drm = tmp.path();
        for dir in ["card1-DSI-1", "card1-DP-1", "card1-Writeback-1"] {
            fs::create_dir_all(sys_drm.join(dir)).unwrap();
        }
        fs::write(sys_drm.join("card1-DSI-1/status"), "connected\n").unwrap();
        fs::write(sys_drm.join("card1-DSI-1/enabled"), "enabled\n").unwrap();
        fs::write(sys_drm.join("card1-DSI-1/dpms"), "On\n").unwrap();
        fs::write(sys_drm.join("card1-DP-1/status"), "disconnected\n").unwrap();
        fs::write(sys_drm.join("card1-Writeback-1/status"), "unknown\n").unwrap();

        let ready = read_wake_display_status(sys_drm);
        assert_eq!(ready.dpms_writes_performed, 0);
        assert_eq!(ready.connectors_checked, 2);
        assert!(ready.has_ready_output());
        assert!(ready.advisory_warning().is_none());
        assert_eq!(ready.internal_panel.as_ref().map(|c| c.name.as_str()), Some("card1-DSI-1"));

        // If kernel reports DSI-1 still Off after wake, emit advisory only and never write DPMS.
        fs::write(sys_drm.join("card1-DSI-1/dpms"), "Off\n").unwrap();
        let waking = read_wake_display_status(sys_drm);
        assert_eq!(waking.dpms_writes_performed, 0);
        assert!(!waking.has_ready_output());
        let warning = waking.advisory_warning().expect("expected advisory warning when panel is Off");
        assert!(warning.contains("card1-DSI-1"));
        assert!(warning.contains("skipping DPMS toggle"));
        assert_eq!(fs::read_to_string(sys_drm.join("card1-DSI-1/dpms")).unwrap(), "Off\n");
    }

    #[test]
    fn virtual_display_env_detection_distinguishes_probe_headless_and_drm() {
        assert!(is_virtual_display_env(Some("probe"), None, None));
        assert!(is_virtual_display_env(Some(" PROBE "), None, None));
        assert!(is_virtual_display_env(None, Some("headless"), None));
        assert!(is_virtual_display_env(Some("drm"), Some("drm,headless"), None));
        assert!(is_virtual_display_env(Some("drm"), None, Some("1")));
        assert!(!is_virtual_display_env(Some("drm"), Some("drm"), Some("0")));
        assert!(!is_virtual_display_env(None, None, None));
        assert!(!is_virtual_display_env(None, Some(" DRM, libinput "), None));
        for backend in ["wayland", "X11", "DRM,WAYLAND", "libinput", "drm,", "unknown"] {
            assert!(is_virtual_display_env(None, Some(backend), None));
        }
        assert!(is_virtual_display_env(Some("nested"), None, None));
        assert!(is_virtual_display_env(None, None, Some("")));
    }

    #[test]
    fn bounded_planes_helper_handles_snapshot_timeout_symlink_and_errors() {
        use std::os::unix::fs::PermissionsExt;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();

        // Missing helper -> Unavailable.
        assert_eq!(
            rt.block_on(run_planes_helper_bounded(
                &tmp.path().join("missing"),
                Duration::from_millis(200),
            )),
            LiveScanoutProbe::Unavailable
        );

        // Valid one-shot JSON output -> Snapshot.
        let ok_script = tmp.path().join("ok-planes");
        fs::write(
            &ok_script,
            "#!/bin/sh\nprintf '%s\\n' '{\"plane\":42,\"type\":\"primary\",\"crtc\":118,\"fb\":201,\"stable\":true,\"rotation_mask\":8,\"destination\":[1080,1920],\"panel_crtc\":118,\"buffer\":[1920,1080]}'\n",
        )
        .unwrap();
        fs::set_permissions(&ok_script, fs::Permissions::from_mode(0o700)).unwrap();
        match rt.block_on(run_planes_helper_bounded(&ok_script, Duration::from_secs(2))) {
            LiveScanoutProbe::Snapshot(bytes) => {
                assert!(String::from_utf8_lossy(&bytes).contains("\"rotation_mask\":8"));
            }
            other => panic!("expected Snapshot, got {other:?}"),
        }

        // Symlinked helper -> refused (Unavailable).
        let link_script = tmp.path().join("link-planes");
        symlink(&ok_script, &link_script).unwrap();
        assert_eq!(
            rt.block_on(run_planes_helper_bounded(&link_script, Duration::from_secs(1))),
            LiveScanoutProbe::Unavailable
        );

        // Non-zero exit -> Unavailable.
        let fail_script = tmp.path().join("fail-planes");
        fs::write(&fail_script, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            rt.block_on(run_planes_helper_bounded(&fail_script, Duration::from_secs(1))),
            LiveScanoutProbe::Unavailable
        );

        // Slow helper -> TimedOut (bounded, non-blocking).
        let slow_script = tmp.path().join("slow-planes");
        fs::write(&slow_script, "#!/bin/sh\nPATH=/usr/bin:/bin\nsleep 5 || while :; do :; done\n").unwrap();
        fs::set_permissions(&slow_script, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            rt.block_on(run_planes_helper_bounded(&slow_script, Duration::from_millis(80))),
            LiveScanoutProbe::TimedOut
        );
    }
}
