//! Odin 3 panel calibration status & Sway DSI-1 60/120Hz refresh switcher.
//!
//! Verified Odin 3 hardware facts (`card1-DSI-1`):
//! - Native modes: `1080x1920@120Hz` (267843 kHz) and `1080x1920@60Hz` (267911 kHz)
//! - Panel orientation: `3` (right), no `VRR_CAPABLE`
//! - Calibration helper: `/usr/libexec/armada/panel-calibration status`

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
#[cfg(any(test, target_os = "linux"))]
use serde_json::Value;

/// Path to the Armada panel-calibration helper on Odin 3.
#[cfg(target_os = "linux")]
pub(crate) const PANEL_CALIBRATION_BIN: &str = "/usr/libexec/armada/panel-calibration";

/// Sway output name corresponding to `card1-DSI-1`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_SWAY_OUTPUT: &str = "DSI-1";

/// Native panel width in pixels (pre-rotation portrait framebuffer).
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NATIVE_WIDTH: u32 = 1080;

/// Native panel height in pixels (pre-rotation portrait framebuffer).
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NATIVE_HEIGHT: u32 = 1920;

/// Read-only orientation-adjusted native panel pixel geometry for the game
/// resolution catalog. Caller must first prove the unique current powered DSI
/// output from the existing observation; no mode/refresh/scale writes here.
/// The portrait timing is never itself the landscape render recommendation,
/// and compositor/UI text scale is not the panel pixel raster.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn native_panel_oriented_pixels(mode: (u32, u32, u32), rotation: Option<&str>) -> Option<(u32, u32)> {
    let (w, h, mhz) = mode;
    if (w, h) != (ODIN3_NATIVE_WIDTH, ODIN3_NATIVE_HEIGHT)
        || OdinRefreshRate::from_mhz(mhz).is_none() { return None; }
    oriented_panel_pixels((w, h), rotation?)
}

/// The eight Wayland/Sway transforms, kept separate from physical mode
/// identity. Neither compositor scale nor refresh changes panel pixel axes.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn known_panel_rotation(rotation: &str) -> Option<&'static str> {
    match rotation {
        "normal" => Some("normal"),
        "90" => Some("90"),
        "180" => Some("180"),
        "270" => Some("270"),
        "flipped" => Some("flipped"),
        "flipped-90" => Some("flipped-90"),
        "flipped-180" => Some("flipped-180"),
        "flipped-270" => Some("flipped-270"),
        _ => None,
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn oriented_panel_pixels(
    (width, height): (u32, u32), rotation: &str,
) -> Option<(u32, u32)> {
    match known_panel_rotation(rotation)? {
        "90" | "270" | "flipped-90" | "flipped-270" => Some((height, width)),
        _ => Some((width, height)),
    }
}

/// Default launcher baseline refresh rate on Odin 3.
pub(crate) const ODIN3_LAUNCHER_BASELINE_RATE: OdinRefreshRate = OdinRefreshRate::Hz120;

/// Filename for persisted panel refresh baseline & per-game overrides.
const PANEL_REFRESH_FILENAME: &str = "panel_refresh.json";

/// Upper size bound for `panel_refresh.json` to guard against corrupt/oversized files.
const MAX_PANEL_REFRESH_BYTES: u64 = 1024 * 1024;

/// Upper sanity bound for refresh rates in Hz.
#[cfg(any(test, target_os = "linux"))]
const MAX_SANE_REFRESH_HZ: u32 = 480;

/// Upper sanity bound for mode dimensions in pixels.
#[cfg(any(test, target_os = "linux"))]
const MAX_SANE_DIMENSION_PX: u32 = 16_384;

/// Maximum allowed length for a Sway output identifier.
#[cfg(any(test, target_os = "linux"))]
const MAX_OUTPUT_NAME_LEN: usize = 64;

/// Parsed output of `/usr/libexec/armada/panel-calibration status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelCalibrationStatus {
    pub(crate) supported: bool,
    pub(crate) saved_120: Option<u32>,
    pub(crate) saved_60: Option<u32>,
    pub(crate) live_120: Option<u32>,
    pub(crate) live_60: Option<u32>,
}

impl PanelCalibrationStatus {
    /// Parse `/usr/libexec/armada/panel-calibration status` JSON safely.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn parse_json(raw: &str) -> Result<Self, &'static str> {
        let root: Value =
            serde_json::from_str(raw).map_err(|_| "invalid panel-calibration status JSON")?;
        let obj = root
            .as_object()
            .ok_or("panel-calibration status root must be a JSON object")?;

        let supported = obj
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (saved_120, saved_60) = extract_frame_len_pair(obj.get("saved"));
        let (live_120, live_60) = extract_frame_len_pair(obj.get("live"));

        Ok(Self {
            supported,
            saved_120,
            saved_60,
            live_120,
            live_60,
        })
    }

    /// True if either saved 120Hz or 60Hz calibration overrides are present.
    pub(crate) const fn has_saved_overrides(&self) -> bool {
        self.saved_120.is_some() || self.saved_60.is_some()
    }

    /// Format effective 120Hz/60Hz frame-length calibration values for UI display.
    ///
    /// Resolves `saved` overrides ahead of `live` values and never emits raw Rust
    /// `Debug` strings (`Some(...)` / `None`).
    #[cfg(test)]
    pub(crate) fn format_timing_summary(&self) -> Option<String> {
        let v120 = self.saved_120.or(self.live_120);
        let v60 = self.saved_60.or(self.live_60);
        match (v120, v60) {
            (Some(a), Some(b)) => Some(format!("120Hz {a} / 60Hz {b}")),
            (Some(a), None) => Some(format!("120Hz {a}")),
            (None, Some(b)) => Some(format!("60Hz {b}")),
            (None, None) => None,
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn extract_frame_len_pair(section: Option<&Value>) -> (Option<u32>, Option<u32>) {
    let Some(map) = section.and_then(Value::as_object) else {
        return (None, None);
    };
    let v120 = map
        .get("frame_len_120")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let v60 = map
        .get("frame_len_60")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    (v120, v60)
}

/// Query `/usr/libexec/armada/panel-calibration status` directly without a shell.
#[cfg(target_os = "linux")]
pub(crate) fn query_panel_calibration_status() -> Result<PanelCalibrationStatus, &'static str> {
    let output = std::process::Command::new(PANEL_CALIBRATION_BIN)
        .arg("status")
        .output()
        .map_err(|_| "failed to execute panel-calibration helper")?;
    if !output.status.success() {
        return Err("panel-calibration status exited with non-zero status");
    }
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|_| "panel-calibration status output is not valid UTF-8")?;
    PanelCalibrationStatus::parse_json(stdout)
}

/// Supported discrete refresh rates on the Odin 3 DSI-1 panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OdinRefreshRate {
    Hz60,
    #[default]
    Hz120,
}

impl OdinRefreshRate {
    /// Numeric refresh rate in Hz.
    pub(crate) const fn as_hz(self) -> u32 {
        match self {
            Self::Hz60 => 60,
            Self::Hz120 => 120,
        }
    }

    /// Map a discrete refresh rate in Hz (`60` or `120`) to [`OdinRefreshRate`].
    pub(crate) const fn from_hz(hz: u32) -> Option<Self> {
        match hz {
            59..=61 => Some(Self::Hz60),
            115..=125 => Some(Self::Hz120),
            _ => None,
        }
    }

    /// Map a Sway millihertz refresh value (e.g. `60000`, `120000`) to [`OdinRefreshRate`].
    pub(crate) const fn from_mhz(mhz: u32) -> Option<Self> {
        Self::from_hz(mhz.saturating_add(500) / 1000)
    }

    /// Human-readable label for UI display.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Hz60 => "60 Hz",
            Self::Hz120 => "120 Hz",
        }
    }
}

impl fmt::Display for OdinRefreshRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}Hz", self.as_hz())
    }
}

/// Validate a Sway output identifier against command injection and flag spoofing.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn validate_sway_output_name(output_name: &str) -> Result<(), &'static str> {
    if output_name.is_empty() {
        return Err("sway output name must not be empty");
    }
    if output_name.len() > MAX_OUTPUT_NAME_LEN {
        return Err("sway output name exceeds maximum length");
    }
    let bytes = output_name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("sway output name must start with an ASCII alphanumeric character");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return Err("sway output name contains disallowed characters");
    }
    Ok(())
}

/// Build an exact Sway IPC mode command: `output <NAME> mode <W>x<H>@<HZ>Hz`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_sway_output_mode_cmd(
    output_name: &str,
    width: u32,
    height: u32,
    hz: u32,
) -> Result<String, &'static str> {
    validate_sway_output_name(output_name)?;
    if width == 0 || height == 0 {
        return Err("mode dimensions must be non-zero");
    }
    if width > MAX_SANE_DIMENSION_PX || height > MAX_SANE_DIMENSION_PX {
        return Err("mode dimensions out of range");
    }
    if hz == 0 || hz > MAX_SANE_REFRESH_HZ {
        return Err("refresh rate out of range");
    }
    Ok(format!("output {output_name} mode {width}x{height}@{hz}Hz"))
}

/// Build the exact Sway IPC mode command for Odin 3's internal `DSI-1` panel.
#[cfg(test)]
pub(crate) fn build_odin3_sway_mode_cmd(rate: OdinRefreshRate) -> String {
    format!(
        "output {ODIN3_SWAY_OUTPUT} mode {ODIN3_NATIVE_WIDTH}x{ODIN3_NATIVE_HEIGHT}@{}Hz",
        rate.as_hz()
    )
}

/// Return true when `path` resolves to an existing executable regular file.
#[cfg(any(test, target_os = "linux"))]
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve the `swaymsg` binary path with injectable inputs for deterministic testing.
///
/// Priority order:
/// 1. Explicit `AURORA_SWAYMSG` override (if executable)
/// 2. Bundled sibling `<exe_dir>/libexec/sway-rotation/swaymsg` (QA `.aurora-qa-fast` & prod `/Aurora/`)
/// 3. Bundled sibling `<exe_dir>/libexec/sway/swaymsg`
/// 4. Sibling `<exe_dir>/swaymsg`
/// 5. System `/usr/bin/swaymsg`
/// 6. First executable `swaymsg` on `$PATH`
/// 7. Bare `"swaymsg"` fallback
#[cfg(any(test, target_os = "linux"))]
fn resolve_swaymsg_bin_with(
    env_override: Option<&std::ffi::OsStr>,
    exe_dir: Option<&Path>,
    system_bin: &Path,
    path_env: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(raw) = env_override
        && !raw.is_empty()
    {
        let candidate = PathBuf::from(raw);
        if is_executable_file(&candidate) {
            return candidate;
        }
    }

    if let Some(dir) = exe_dir {
        for rel in [
            "libexec/sway-rotation/swaymsg",
            "libexec/sway/swaymsg",
            "swaymsg",
        ] {
            let candidate = dir.join(rel);
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }

    if is_executable_file(system_bin) {
        return system_bin.to_path_buf();
    }

    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("swaymsg");
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }

    PathBuf::from("swaymsg")
}

/// Resolve the `swaymsg` executable on Odin 3 where `swaymsg` is bundled under
/// `<aurora_exe_dir>/libexec/sway-rotation/swaymsg` rather than `/usr/bin`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn resolve_swaymsg_bin() -> PathBuf {
    let env_override = std::env::var_os("AURORA_SWAYMSG");
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let path_env = std::env::var_os("PATH");
    resolve_swaymsg_bin_with(
        env_override.as_deref(),
        exe_dir,
        Path::new("/usr/bin/swaymsg"),
        path_env.as_deref(),
    )
}

#[cfg(any(test, target_os = "linux"))]
fn parse_sway_ipc_socket_pid(file_name: &str, uid: u32) -> Option<u32> {
    let prefix = format!("sway-ipc.{uid}.");
    let rest = file_name.strip_prefix(&prefix)?;
    let pid_str = rest.strip_suffix(".sock")?;
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok()
}

/// Resolve `SWAYSOCK` from the environment or fall back to scanning
/// `<runtime_dir>/sway-ipc.<uid>.*.sock` for a live Sway IPC socket.
#[cfg(any(test, target_os = "linux"))]
fn resolve_swaysock_with(
    env_swaysock: Option<&std::ffi::OsStr>,
    runtime_dir: Option<&Path>,
    uid: u32,
    mut is_live_socket: impl FnMut(&Path, u32, u32) -> bool,
) -> Option<PathBuf> {
    if let Some(val) = env_swaysock
        && !val.is_empty()
    {
        return Some(PathBuf::from(val));
    }
    let dir = runtime_dir?;
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<(std::time::SystemTime, u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let Some(pid) = parse_sway_ipc_socket_pid(name_str, uid) else {
            continue;
        };
        let path = entry.path();
        if !is_live_socket(&path, uid, pid) {
            continue;
        }
        let mtime = std::fs::symlink_metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((mtime, pid, path));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|(_, _, path)| path)
}

#[cfg(target_os = "linux")]
fn is_live_sway_ipc_socket(path: &Path, expected_uid: u32, expected_pid: u32) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink()
        || !meta.file_type().is_socket()
        || meta.uid() != expected_uid
    {
        return false;
    }
    // An unresponsive compositor can also fill its AF_UNIX accept queue.
    // Verify the same peer with a nonblocking local connect; EAGAIN or any
    // incomplete connection is unavailable, never an accepted alternate peer.
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un is an integer family and a fixed char array.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return false;
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, byte) in address.sun_path.iter_mut().zip(bytes.iter()) { *dst = *byte as libc::c_char; }
    let len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: create an owned nonblocking local socket, never a global handle.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 { return false; }
    let stream = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: initialized sockaddr_un of the exact length and an owned socket.
    if unsafe { libc::connect(stream.as_raw_fd(), (&raw const address).cast::<libc::sockaddr>(), len) } != 0 {
        return false;
    }
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream` is an open Unix domain socket and `cred`/`len` point to valid storage.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    rc == 0
        && len as usize == std::mem::size_of::<libc::ucred>()
        && cred.uid == expected_uid
        && cred.pid == expected_pid as libc::pid_t
}

/// Resolve the active Sway IPC socket from `SWAYSOCK`, falling back to scanning
/// `$XDG_RUNTIME_DIR` / `/run/user/<uid>/sway-ipc.<uid>.*.sock` for a live socket.
#[cfg(target_os = "linux")]
fn resolve_swaysock() -> Option<PathBuf> {
    let env_sock = std::env::var_os("SWAYSOCK");
    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let default_runtime = PathBuf::from(format!("/run/user/{uid}"));
    let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if let Some(found) = resolve_swaysock_with(
        env_sock.as_deref(),
        xdg_runtime.as_deref().or(Some(default_runtime.as_path())),
        uid,
        is_live_sway_ipc_socket,
    ) {
        return Some(found);
    }
    if xdg_runtime
        .as_deref()
        .is_some_and(|dir| dir != default_runtime.as_path())
    {
        return resolve_swaysock_with(
            None,
            Some(default_runtime.as_path()),
            uid,
            is_live_sway_ipc_socket,
        );
    }
    None
}

#[cfg(any(test, target_os = "linux"))]
fn build_swaymsg_command(swaymsg_bin: &Path, swaysock: Option<&Path>) -> std::process::Command {
    let mut cmd = std::process::Command::new(swaymsg_bin);
    if let Some(sock) = swaysock {
        cmd.env("SWAYSOCK", sock);
    }
    cmd
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn build_sway_get_outputs_command(
    swaymsg_bin: &Path,
    swaysock: Option<&Path>,
) -> std::process::Command {
    let mut cmd = build_swaymsg_command(swaymsg_bin, swaysock);
    cmd.args(["-t", "get_outputs", "-r"]);
    cmd
}

#[cfg(any(test, target_os = "linux"))]
fn build_sway_apply_mode_command(
    swaymsg_bin: &Path,
    swaysock: Option<&Path>,
    mode_cmd: &str,
) -> std::process::Command {
    let mut cmd = build_swaymsg_command(swaymsg_bin, swaysock);
    cmd.args(["-r", "--"]).arg(mode_cmd);
    cmd
}

// One bounded command lane for readback and setters, including the existing
// nonmanaged fallback. Do not block in Command::output/wait_with_output: a
// hung compositor, a full output pipe or an inherited descriptor can stall
// a refresh writer even after the direct child has exited.
#[cfg(any(test, target_os = "linux"))]
const REFRESH_COMMAND_TIMEOUT_ERROR: &str = "panel refresh command timed out";
#[cfg(target_os = "linux")]
const REFRESH_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);
#[cfg(target_os = "linux")]
const REFRESH_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(10);
#[cfg(target_os = "linux")]
const REFRESH_REAP_GRACE: std::time::Duration = std::time::Duration::from_millis(250);
#[cfg(target_os = "linux")]
const REFRESH_STDOUT_LIMIT: usize = 1024 * 1024;
#[cfg(target_os = "linux")]
const REFRESH_STDERR_LIMIT: usize = 64 * 1024;

// Retain the sole owned child if even termination cannot be reaped within
// the grace period. No new child may start until its actual exit is reaped;
// no detached waiting thread, PID guessing, shared-process kill or lock leak.
#[cfg(target_os = "linux")]
static REFRESH_COMMAND_SLOT: Mutex<Option<std::process::Child>> = Mutex::new(None);

#[cfg(any(test, target_os = "linux"))]
fn await_refresh_command<T>(
    mut poll: impl FnMut() -> Result<Option<T>, &'static str>,
    mut expired: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> Result<T, &'static str> {
    loop {
        if expired() { return Err(REFRESH_COMMAND_TIMEOUT_ERROR); }
        if let Some(result) = poll()? {
            return if expired() { Err(REFRESH_COMMAND_TIMEOUT_ERROR) } else { Ok(result) };
        }
        pause();
    }
}

#[cfg(any(test, target_os = "linux"))]
fn finish_refresh_command<T>(
    result: Result<T, &'static str>, retire_owned: impl FnOnce(),
) -> Result<T, &'static str> {
    if result.is_err() { retire_owned(); }
    result
}

#[cfg(target_os = "linux")]
fn refresh_pipe_nonblocking(fd: std::os::fd::RawFd) -> Result<(), &'static str> {
    // SAFETY: caller owns this live output pipe; only status flags are changed.
    let old = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if old < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, old | libc::O_NONBLOCK) } < 0 {
        return Err("panel refresh output pipe unavailable");
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux"))]
fn drain_refresh_pipe(
    pipe: &mut impl Read, bytes: &mut Vec<u8>, limit: usize,
) -> Result<bool, &'static str> {
    // The real pipe is nonblocking. Even an always-writable child gets a
    // bounded burst before checking the clock/status and its other pipe.
    let mut buf = [0u8; 8192];
    for _ in 0..16 {
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                if n > limit.saturating_sub(bytes.len()) {
                    return Err("panel refresh command output exceeds limit");
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("panel refresh output read failed"),
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn retire_refresh_child(mut child: std::process::Child, retired: &mut Option<std::process::Child>) {
    // Only this exact Child is ours. Close our pipes regardless of whether it
    // has already exited; an inherited descriptor cannot keep this wait open.
    drop(child.stdout.take());
    drop(child.stderr.take());
    if matches!(child.try_wait(), Ok(Some(_))) { return; }
    let until = std::time::Instant::now() + REFRESH_REAP_GRACE;
    // Child::kill only signals our un-reaped owned child, not a process group.
    loop {
        match child.kill() {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted
                && std::time::Instant::now() < until => continue,
            _ => break,
        }
    }
    while std::time::Instant::now() < until {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(REFRESH_POLL_STEP),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    *retired = Some(child);
    tracing::warn!("panel refresh owned child termination not yet reaped; new commands blocked");
}

#[cfg(target_os = "linux")]
fn bounded_refresh_output_while(cmd: &mut std::process::Command, current: &impl Fn() -> bool)
    -> Result<std::process::Output, &'static str> {
    use std::os::fd::AsRawFd;
    use std::process::{Output, Stdio};
    use std::sync::TryLockError;
    use std::time::Instant;
    // The deadline includes waiting for another refresh read, not a second
    // independent unbounded mutex wait. No background reader threads.
    let until = Instant::now() + REFRESH_COMMAND_TIMEOUT;
    let mut slot = loop {
        if !current() { return Err("refresh context superseded"); }
        if Instant::now() >= until { return Err(REFRESH_COMMAND_TIMEOUT_ERROR); }
        match REFRESH_COMMAND_SLOT.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::WouldBlock) => std::thread::sleep(REFRESH_POLL_STEP),
            Err(TryLockError::Poisoned(_)) => return Err("panel refresh command lane unavailable"),
        }
    };
    if let Some(child) = slot.as_mut() {
        match child.try_wait() {
            Ok(Some(_)) => *slot = None,
            _ => return Err("previous panel refresh child not reaped"),
        }
    }
    if Instant::now() >= until { return Err(REFRESH_COMMAND_TIMEOUT_ERROR); }
    if !current() { return Err("refresh context superseded"); }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|_| "failed to spawn panel refresh command")?;
    let prepared = child.stdout.as_ref().ok_or("panel refresh stdout unavailable")
        .and_then(|pipe| refresh_pipe_nonblocking(pipe.as_raw_fd()))
        .and_then(|_| child.stderr.as_ref().ok_or("panel refresh stderr unavailable"))
        .and_then(|pipe| refresh_pipe_nonblocking(pipe.as_raw_fd()));
    if let Err(err) = prepared {
        retire_refresh_child(child, &mut slot);
        return Err(err);
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut out_eof = false;
    let mut err_eof = false;
    let mut status = None;
    let result = await_refresh_command(|| {
        if !current() { return Err("refresh context superseded"); }
        if !out_eof {
            out_eof = drain_refresh_pipe(child.stdout.as_mut().ok_or("panel refresh stdout unavailable")?,
                &mut stdout, REFRESH_STDOUT_LIMIT)?;
        }
        if !err_eof {
            err_eof = drain_refresh_pipe(child.stderr.as_mut().ok_or("panel refresh stderr unavailable")?,
                &mut stderr, REFRESH_STDERR_LIMIT)?;
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(value) => status = value,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {},
                Err(_) => return Err("panel refresh child wait failed"),
            }
        }
        if out_eof && err_eof && let Some(status) = status.take() {
            Ok(Some(Output { status, stdout: std::mem::take(&mut stdout), stderr: std::mem::take(&mut stderr) }))
        } else { Ok(None) }
    }, || Instant::now() >= until, || std::thread::sleep(REFRESH_POLL_STEP));
    let result = if result.is_ok() && !current() { Err("refresh context superseded") } else { result };
    finish_refresh_command(result, || retire_refresh_child(child, &mut slot))
}

/// Backend interface for applying a discrete [`OdinRefreshRate`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) trait RefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str>;
}

/// Live Sway IPC refresh applier invoking `swaymsg -- <cmd>` without a shell.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwayRefreshApplier {
    output_name: String,
    width: u32,
    height: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl SwayRefreshApplier {
    /// Create an applier targeting Odin 3's verified `DSI-1` `1080x1920` panel.
    pub(crate) fn odin3() -> Self {
        Self {
            output_name: ODIN3_SWAY_OUTPUT.to_owned(),
            width: ODIN3_NATIVE_WIDTH,
            height: ODIN3_NATIVE_HEIGHT,
        }
    }

    /// Build the exact Sway IPC command string for `rate`.
    pub(crate) fn command_for(&self, rate: OdinRefreshRate) -> Result<String, &'static str> {
        build_sway_output_mode_cmd(&self.output_name, self.width, self.height, rate.as_hz())
    }

    #[cfg(target_os = "linux")]
    fn apply_rate_with_socket(
        &self,
        rate: OdinRefreshRate,
        swaysock: Option<&Path>,
    ) -> Result<(), &'static str> {
        self.apply_rate_with_socket_current(rate, swaysock, &|| true)
    }
    #[cfg(target_os = "linux")]
    fn apply_rate_with_socket_current(
        &self, rate: OdinRefreshRate, swaysock: Option<&Path>, current: &impl Fn() -> bool,
    ) -> Result<(), &'static str> {
        Self::apply_command_with_socket(&self.command_for(rate)?, swaysock, current)
    }

    #[cfg(target_os = "linux")]
    fn apply_command_with_socket(
        cmd: &str, swaysock: Option<&Path>, current: &impl Fn() -> bool,
    ) -> Result<(), &'static str> {
        let swaymsg = resolve_swaymsg_bin();
        let reply = bounded_refresh_output_while(&mut build_sway_apply_mode_command(&swaymsg, swaysock, cmd), current)
            .map_err(|err| {
                tracing::warn!(
                    swaymsg = %swaymsg.display(),
                    swaysock = ?swaysock,
                    error = %err,
                    "bounded swaymsg panel refresh switch failed"
                );
                err
            })?;
        if reply.status.success() && sway_mode_accepted(&reply.stdout) {
            Ok(())
        } else {
            let stdout = String::from_utf8_lossy(&reply.stdout);
            let stderr = String::from_utf8_lossy(&reply.stderr);
            tracing::warn!(
                swaymsg = %swaymsg.display(),
                swaysock = ?swaysock,
                cmd = %cmd,
                status = ?reply.status.code(),
                stdout = %stdout.trim(),
                stderr = %stderr.trim(),
                "swaymsg rejected panel refresh output mode command"
            );
            Err("swaymsg rejected output mode command")
        }
    }
}

// swaymsg can exit successfully while returning a negative per-command receipt.
#[cfg(any(test, target_os = "linux"))]
fn sway_mode_accepted(raw: &[u8]) -> bool {
    serde_json::from_slice::<Value>(raw).ok().is_some_and(|reply|
        reply.as_array().is_some_and(|rows| rows.len() == 1
            && rows[0].get("success").and_then(Value::as_bool) == Some(true)))
}

#[cfg(any(test, target_os = "linux"))]
impl RefreshApplier for SwayRefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        #[cfg(target_os = "linux")]
        {
            let swaysock = resolve_swaysock();
            self.apply_rate_with_socket(rate, swaysock.as_deref())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self.command_for(rate)?;
            Err("sway output switching is only supported on Linux")
        }
    }
}

/// Build a validated `kscreen-doctor` output mode argument:
/// `output.<NAME>.mode.<W>x<H>@<HZ>`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_kscreen_doctor_mode_arg(
    output_name: &str,
    width: u32,
    height: u32,
    hz: u32,
) -> Result<String, &'static str> {
    validate_sway_output_name(output_name)?;
    if width == 0 || height == 0 {
        return Err("mode dimensions must be non-zero");
    }
    if width > MAX_SANE_DIMENSION_PX || height > MAX_SANE_DIMENSION_PX {
        return Err("mode dimensions out of range");
    }
    if hz == 0 || hz > MAX_SANE_REFRESH_HZ {
        return Err("refresh rate out of range");
    }
    Ok(format!("output.{output_name}.mode.{width}x{height}@{hz}"))
}

/// Fallback KWin/Plasma refresh applier invoking `kscreen-doctor` directly without a shell
/// when `SWAYSOCK` is unset.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KScreenDoctorRefreshApplier {
    output_name: String,
    width: u32,
    height: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl KScreenDoctorRefreshApplier {
    /// Create a KWin applier targeting Odin 3's `DSI-1` `1080x1920` panel.
    pub(crate) fn odin3() -> Self {
        Self {
            output_name: ODIN3_SWAY_OUTPUT.to_owned(),
            width: ODIN3_NATIVE_WIDTH,
            height: ODIN3_NATIVE_HEIGHT,
        }
    }

    /// Build the exact `kscreen-doctor` argv token for `rate`.
    pub(crate) fn mode_arg_for(&self, rate: OdinRefreshRate) -> Result<String, &'static str> {
        build_kscreen_doctor_mode_arg(&self.output_name, self.width, self.height, rate.as_hz())
    }

    #[cfg(target_os = "linux")]
    fn apply_rate_current(&self, rate: OdinRefreshRate, current: &impl Fn() -> bool) -> Result<(), &'static str> {
        let arg = self.mode_arg_for(rate)?;
        let output = bounded_refresh_output_while(std::process::Command::new("kscreen-doctor").arg(&arg), current)?;
        if output.status.success() { Ok(()) }
        else { Err("kscreen-doctor rejected output mode command") }
    }
}

#[cfg(any(test, target_os = "linux"))]
impl RefreshApplier for KScreenDoctorRefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        #[cfg(target_os = "linux")]
        {
            self.apply_rate_current(rate, &|| true)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self.mode_arg_for(rate)?;
            Err("kscreen-doctor output switching is only supported on Linux")
        }
    }
}

/// Parse `swaymsg -t get_outputs -r` JSON to detect the active refresh rate of `output_name`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_sway_get_outputs_refresh(
    raw: &str,
    output_name: &str,
) -> Option<OdinRefreshRate> {
    OdinRefreshRate::from_mhz(parse_sway_get_outputs_mhz(raw, output_name)?)
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn unique_active_sway_output<'a>(outputs: &'a [Value], name: &str) -> Option<&'a Value> {
    // Count all records before testing activity: a stale inactive twin still
    // makes the connector ambiguous. Older Sway replies can omit power.
    let mut matching = outputs.iter().filter(|out| out["name"].as_str() == Some(name));
    let out = matching.next()?;
    (matching.next().is_none() && out["active"].as_bool() == Some(true)
        && out.get("power").is_none_or(|power| power.as_bool() == Some(true)))
        .then_some(out)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_sway_get_outputs_mhz(raw: &str, output_name: &str) -> Option<u32> {
    let root: Value = serde_json::from_str(raw).ok()?;
    // Both nominal transaction/baseline readback and exact presentation
    // must establish the same DSI witness before mapping to a manual family.
    if output_name == ODIN3_SWAY_OUTPUT {
        return observed_native_panel_mhz(&root);
    }
    let out = unique_active_sway_output(root.as_array()?, output_name)?;
    let mhz = u32::try_from(out["current_mode"]["refresh"].as_u64()?).ok()?;
    OdinRefreshRate::from_mhz(mhz).map(|_| mhz)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct SwayPanelTiming {
    width: u32,
    height: u32,
    mhz: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl SwayPanelTiming {
    fn from_json(mode: &Value) -> Option<Self> {
        let width = u32::try_from(mode["width"].as_u64()?).ok()?;
        let height = u32::try_from(mode["height"].as_u64()?).ok()?;
        let mhz = u32::try_from(mode["refresh"].as_u64()?).ok()?;
        (width > 0 && height > 0 && width <= MAX_SANE_DIMENSION_PX
            && height <= MAX_SANE_DIMENSION_PX && mhz > 0 && mhz <= MAX_SANE_REFRESH_HZ * 1000)
            .then_some(Self { width, height, mhz })
    }

    fn geometry(self) -> (u32, u32) { (self.width, self.height) }
    fn is_native(self) -> bool { self.geometry() == (ODIN3_NATIVE_WIDTH, ODIN3_NATIVE_HEIGHT) }

    fn command(self) -> String {
        let hz = self.mhz / 1000;
        let fraction = self.mhz % 1000;
        // No --custom and no rotated logical dimensions. This timing was
        // admitted from the exact current Sway roster, including its mHz.
        if fraction == 0 {
            format!("output {ODIN3_SWAY_OUTPUT} mode {}x{}@{hz}Hz", self.width, self.height)
        } else {
            format!("output {ODIN3_SWAY_OUTPUT} mode {}x{}@{hz}.{fraction:03}Hz", self.width, self.height)
        }
    }
}

// Only used inside the already-bound Sway socket and refresh writer lease.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SwayPanelScope {
    id: u64,
    rotation: &'static str,
    geometry: (u32, u32),
    roster: Vec<SwayPanelTiming>,
}

#[cfg(any(test, target_os = "linux"))]
struct SwayPanelReadback {
    current: SwayPanelTiming,
    scope: Option<SwayPanelScope>,
    settings_owner: Option<SettingsPanelOwner>,
}

// Additional authority for an explicit Settings choice, never required by QAM,
// legacy read-only telemetry or the automatic return worker.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct SettingsPeerState {
    identity: [Option<String>; 3],
    mode: SwayPanelTiming,
    power: Option<bool>,
    rotation: Option<&'static str>,
    scale_bits: Option<u64>,
    scale_filter: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct SettingsPanelOwner {
    identity: [Option<String>; 3],
    topology: Vec<(String, u64, Option<SettingsPeerState>)>,
}

#[cfg(any(test, target_os = "linux"))]
impl SettingsPanelOwner {
    fn optional<T>(
        row: &Value, key: &str, read: impl FnOnce(&Value) -> Option<T>,
    ) -> Option<Option<T>> {
        match row.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(value) => read(value).map(Some),
        }
    }

    fn descriptor(value: &Value) -> Option<String> {
        let text = value.as_str()?;
        (text.len() <= 512).then(|| text.to_owned())
    }

    fn identity(row: &Value) -> Option<[Option<String>; 3]> {
        Some([
            Self::optional(row, "make", Self::descriptor)?,
            Self::optional(row, "model", Self::descriptor)?,
            Self::optional(row, "serial", Self::descriptor)?,
        ])
    }

    fn peer_mode(value: &Value) -> Option<SwayPanelTiming> {
        let mode = SwayPanelTiming {
            width: u32::try_from(value["width"].as_u64()?).ok()?,
            height: u32::try_from(value["height"].as_u64()?).ok()?,
            mhz: u32::try_from(value["refresh"].as_u64()?).ok()?,
        };
        // Match dock_profile managed output protocol bounds, not the DSI timing limits.
        (mode.width > 0 && mode.width <= 32_768 && mode.height > 0
            && mode.height <= 32_768 && mode.mhz > 0 && mode.mhz <= 1_000_000)
            .then_some(mode)
    }

    fn from_rows(rows: &[Value], panel: &Value) -> Option<Self> {
        if rows.len() > 64 { return None; }
        let mut topology: Vec<(String, u64, Option<SettingsPeerState>)> = Vec::new();
        for row in rows {
            if row.get("non_desktop").is_some_and(|v| v.as_bool() == Some(true)) { continue; }
            if !row["active"].as_bool()? { continue; }
            let name = row["name"].as_str()?;
            let id = row["id"].as_u64()?;
            if name.is_empty() || name.len() > 128 || id == 0
                || topology.iter().any(|(n,i,_)| n == name || *i == id) { return None; }
            // A dock may change mode/scale or even replace a head while Sway
            // still reports the same connector/id. Retire explicit Settings
            // intent on that observation, but leave DSI's hardware scope
            // and automatic return epoch alone. Do not track DSI's current
            // timing here: the reviewed refresh operation changes it itself.
            let peer = if std::ptr::eq(row, panel) {
                None
            } else {
                Some(SettingsPeerState {
                    identity: Self::identity(row)?,
                    mode: Self::peer_mode(&row["current_mode"])?,
                    power: Self::optional(row, "power", Value::as_bool)?,
                    rotation: Self::optional(row, "transform", |v| known_panel_rotation(v.as_str()?))?,
                    scale_bits: Self::optional(row, "scale", |v| {
                        let n = v.as_f64()?;
                        (n.is_finite() && n > 0.0).then(|| n.to_bits())
                    })?,
                    scale_filter: Self::optional(row, "scale_filter", Self::descriptor)?,
                })
            };
            topology.push((name.to_owned(), id, peer));
        }
        topology.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Some(Self { identity: Self::identity(panel)?, topology })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct SettingsPanelTicket {
    scope: SwayPanelScope,
    owner: SettingsPanelOwner,
    original: SwayPanelTiming,
    socket: (u64, u64),
    topology_epoch: u64,
    owner_epoch: u64,
    operation: u64,
}

impl SwayPanelScope {
    fn unique_rate(&self, rate: OdinRefreshRate) -> Option<SwayPanelTiming> {
        let mut rows = self.roster.iter().copied().filter(|mode| (mode.width, mode.height) == self.geometry
            && OdinRefreshRate::from_mhz(mode.mhz) == Some(rate));
        let first = rows.next()?;
        rows.next().is_none().then_some(first)
    }
}

impl SettingsPanelTicket {
    pub(crate) fn allows(&self, rate: OdinRefreshRate) -> bool { self.scope.unique_rate(rate).is_some() }
}

#[cfg(any(test, target_os = "linux"))]
impl SettingsPanelTicket {
    #[cfg(test)]
    pub(crate) fn fixture(rows: &Value, epoch: u64, operation: u64) -> Option<Self> {
        Self::new(SwayPanelReadback::from_outputs(rows)?, (7, 17), epoch, epoch, operation)
    }
    fn new(sample: SwayPanelReadback, socket: (u64, u64), topology_epoch: u64, owner_epoch: u64, operation: u64) -> Option<Self> {
        sample.transaction_rate()?;
        Some(Self { scope: sample.scope?, owner: sample.settings_owner?, original: sample.current,
            socket, topology_epoch, owner_epoch, operation })
    }

    pub(crate) fn mhz(&self) -> u32 { self.original.mhz }

    #[cfg(target_os = "linux")]
    pub(crate) fn generation_current(&self) -> bool {
        ACTIVE_REFRESH_QUEUE.lock().is_ok_and(|queue| queue.current_panel_ticket(self.topology_epoch)
            && queue.panel_scope.as_ref() == Some(&self.scope) && queue.settings_epoch == self.owner_epoch
            && queue.settings_owner.as_ref() == Some(&self.owner)
            && ACTIVE_REFRESH_GENERATION.load(Ordering::Acquire) == self.operation)
    }
}

// The UI's GET_OUTPUTS inherits SWAYSOCK. Stamp that exact endpoint on both
// sides of the read; do not grant the result to a later discovered socket.
#[cfg(target_os = "linux")]
pub(crate) fn settings_panel_sample_start() -> Option<((u64, u64), u64)> {
    Some((BoundRefresh::stamp(Path::new(&std::env::var_os("SWAYSOCK")?))?,
        ACTIVE_REFRESH_GENERATION.load(Ordering::Acquire)))
}

#[cfg(target_os = "linux")]
pub(crate) fn capture_settings_panel(outputs: &Value, before: Option<((u64, u64), u64)>) -> Option<SettingsPanelTicket> {
    let (socket, operation) = before?;
    if settings_panel_sample_start() != before { return None; }
    let sample = SwayPanelReadback::from_outputs(outputs)?;
    let queue = ACTIVE_REFRESH_QUEUE.lock().ok()?;
    if queue.panel_scope != sample.scope || queue.settings_owner != sample.settings_owner
        || !queue.current_panel_ticket(queue.panel_ticket)
        || ACTIVE_REFRESH_GENERATION.load(Ordering::Acquire) != operation { return None; }
    SettingsPanelTicket::new(sample, socket, queue.panel_ticket, queue.settings_epoch, operation)
}

#[cfg(any(test, target_os = "linux"))]
impl SwayPanelReadback {
    fn from_outputs(outputs: &Value) -> Option<Self> {
        let rows = outputs.as_array()?;
        let panel = unique_active_sway_output(rows, ODIN3_SWAY_OUTPUT)?;
        if panel["non_desktop"].as_bool() == Some(true) { return None; }
        let current = SwayPanelTiming::from_json(&panel["current_mode"])?;
        OdinRefreshRate::from_mhz(current.mhz)?;
        let rotation = panel["transform"].as_str().and_then(known_panel_rotation);
        let native = current.is_native();
        // Preserve legacy native-only readback when no roster is provided.
        // A different raw timing is evidence only on a powered, positively
        // identified internal-only output, never inferred from rotation.
        let powered = panel["power"].as_bool() == Some(true);
        let internal_only = rows.iter().filter(|row| row["non_desktop"].as_bool() != Some(true))
            .all(|row| std::ptr::eq(row, panel) || row["active"].as_bool() == Some(false));
        if !native && (!powered || !internal_only || rotation.is_none()
            || panel["non_desktop"].as_bool() != Some(false))
        {
            return None;
        }
        let mut roster = match panel.get("modes") {
            Some(modes) => {
                let modes = modes.as_array()?;
                if modes.len() > 256 { return None; }
                let modes: Vec<_> = modes.iter().map(SwayPanelTiming::from_json).collect::<Option<_>>()?;
                if modes.iter().filter(|&&mode| mode == current).count() != 1 { return None; }
                modes
            }
            None if native => Vec::new(),
            None => return None,
        };
        let id = panel["id"].as_u64().filter(|&id| id != 0
            && rows.iter().filter(|row| row["id"].as_u64() == Some(id)).count() == 1);
        roster.sort_unstable();
        let scope = id.zip(rotation).filter(|_| powered && !roster.is_empty())
            .map(|(id, rotation)| SwayPanelScope {
                id, rotation, geometry: current.geometry(), roster,
            });
        if !native && scope.is_none() { return None; }
        Some(Self { current, scope, settings_owner: SettingsPanelOwner::from_rows(rows, panel) })
    }

    // Exact presentation may be available from a legacy read-only report.
    // A no-op or rollback receipt must satisfy the same unique, restorable
    // timing and connector identity as a write, not just a rounded label.
    fn transaction_rate(&self) -> Option<OdinRefreshRate> {
        let rate = OdinRefreshRate::from_mhz(self.current.mhz)?;
        (self.refresh_target(rate)? == self.current).then_some(rate)
    }

    fn refresh_target(&self, rate: OdinRefreshRate) -> Option<SwayPanelTiming> {
        let scope = self.scope.as_ref()?;
        // Both the requested timing and the exact previous timing must be
        // restorable in the same raw geometry; nominal labels are not enough.
        let previous = OdinRefreshRate::from_mhz(self.current.mhz)?;
        if scope.unique_rate(previous)? != self.current { return None; }
        scope.unique_rate(rate)
    }

    /// Extract a verifiable internal panel scope whose current timing is
    /// uniquely restorable in the same raw geometry. Returns `None` while
    /// `DSI-1` is absent, inactive, unpowered, duplicated, or unverifiable.
    fn verifiable_scope(outputs: &Value) -> Option<SwayPanelScope> {
        let readback = Self::from_outputs(outputs)?;
        readback.transaction_rate()?;
        readback.scope
    }
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct SwayRefreshFence {
    first: std::cell::OnceCell<Option<SwayPanelScope>>,
    retired: std::cell::Cell<bool>,
    reviewed: Option<SettingsPanelTicket>,
    issued: std::cell::Cell<bool>,
}

#[cfg(any(test, target_os = "linux"))]
impl SwayRefreshFence {
    fn accept(&self, observed: Option<SwayPanelReadback>) -> Option<SwayPanelReadback> {
        if self.retired.get() { return None; }
        // Never rebind the transaction (including rollback) after a lost,
        // unverified or different head. Even a later identical timing cannot
        // resurrect permission through a retired observation.
        if let Some(observed) = observed
            && self.reviewed.as_ref().is_none_or(|r| observed.scope.as_ref() == Some(&r.scope)
                && observed.settings_owner.as_ref() == Some(&r.owner)
                && (self.issued.get() || observed.current == r.original))
            && self.first.get_or_init(|| observed.scope.clone()) == &observed.scope
        {
            return Some(observed);
        }
        self.retired.set(true);
        None
    }

    fn issue_with(&self, live: SwayPanelReadback, rate: OdinRefreshRate, current: impl Fn() -> bool,
        issue: impl FnOnce(&str) -> Result<(), &'static str>) -> Result<(), &'static str> {
        let target = live.refresh_target(rate).ok_or("exact same-geometry panel timing unavailable")?;
        if self.retired.get() || !current() { return Err("refresh context superseded"); }
        // Only this setter may change timing. Keep the exact initial mHz
        // pinned through the final pre-command sample, not just the first.
        self.issued.set(true);
        issue(&target.command())
    }
}

/// Exact timing of the native panel connector (not a native-raster guess).
/// An alternate resolution still needs a positive current route and mode
/// roster; callers receive only timing, not permission to apply a mode.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn observed_native_panel_mhz(outputs: &Value) -> Option<u32> {
    Some(SwayPanelReadback::from_outputs(outputs)?.current.mhz)
}

/// Strip ANSI CSI escape sequences (`\x1b[...m`) emitted by `kscreen-doctor -o`.
#[cfg(any(test, target_os = "linux"))]
fn strip_ansi_csi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parse `kscreen-doctor -o` output to detect the active (`*`) refresh rate of `output_name`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_kscreen_doctor_outputs_refresh(
    raw: &str,
    output_name: &str,
) -> Option<OdinRefreshRate> {
    let clean = strip_ansi_csi(raw);
    let (mut in_target, mut seen, mut enabled) = (false, false, false);
    let mut selected = None;
    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(header) = trimmed.strip_prefix("Output:") {
            let mut fields = header.split_whitespace();
            let index = fields.next();
            in_target = fields.next() == Some(output_name);
            if in_target {
                if seen || index?.parse::<u32>().is_err() { return None; }
                seen = true;
            }
            continue;
        }
        if !in_target { continue; }
        match trimmed {
            "enabled" => { enabled = true; continue; }
            "disabled" | "disconnected" => return None,
            _ => {}
        }
        let Some(modes) = trimmed.strip_prefix("Modes:") else { continue; };
        for token in modes.split_whitespace().filter(|t| t.contains('*')) {
            // A second marked mode, even in the same nominal family, cannot
            // confirm the current timing of the fixed-raster Plasma setter.
            if selected.is_some() { return None; }
            let data = token.trim_end_matches(['*', '!']);
            if token[data.len()..].matches('*').count() != 1 { return None; }
            let (index, mode) = data.split_once(':')?;
            let _ = index.parse::<u32>().ok()?;
            let (geometry, hz) = mode.split_once('@')?;
            let (width, height) = geometry.split_once('x')?;
            if (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?)
                != (ODIN3_NATIVE_WIDTH, ODIN3_NATIVE_HEIGHT) { return None; }
            let hz = hz.parse::<f64>().ok()?;
            if !hz.is_finite() || hz <= 0.0 { return None; }
            selected = Some(OdinRefreshRate::from_hz(hz.round() as u32)?);
        }
    }
    if enabled { selected } else { None }
}

/// Probe the live Odin 3 `DSI-1` refresh rate read-only via Sway `GET_OUTPUTS`
/// when a Sway IPC socket is active, or `kscreen-doctor -o` under Plasma/KWin.
pub(crate) fn probe_live_odin3_refresh_rate() -> Option<OdinRefreshRate> {
    #[cfg(target_os = "linux")]
    {
        // Resume and detached baseline discovery are read-only, but must
        // bind the same backend as the writer. A missing managed Sway head
        // is unknown; an installed kscreen-doctor is not fallback evidence.
        let endpoint = BoundRefresh::open()?;
        if endpoint.path.is_some() {
            OdinRefreshRate::from_mhz(endpoint.probe_mhz()?)
        } else {
            endpoint.probe()
        }
    }
    #[cfg(not(target_os = "linux"))]
    { None }
}

#[cfg(target_os = "linux")]
fn probe_plasma_refresh_rate_while(current: &impl Fn() -> bool) -> Option<OdinRefreshRate> {
    if !current() { return None; }
    let output = bounded_refresh_output_while(std::process::Command::new("kscreen-doctor").arg("-o"), current).ok()?;
    if output.status.success() {
        let stdout = std::str::from_utf8(&output.stdout).ok()?;
        return parse_kscreen_doctor_outputs_refresh(stdout, ODIN3_SWAY_OUTPUT);
    }
    None
}

/// Apply `rate` to Odin 3 `DSI-1` using Sway IPC when a Sway IPC socket is active, or
/// validated `kscreen-doctor` fallback when running under Plasma/KWin.
#[cfg(target_os = "linux")]
pub(crate) fn apply_odin3_refresh_rate(rate: OdinRefreshRate) -> Result<(), &'static str> {
    let _ = poll_internal_resolution_lease();
    let _writer = REFRESH_APPLY_LOCK.lock().map_err(|_| "panel writer unavailable")?;
    if internal_resolution_leased() { return Err("Internal resolution review in progress"); }
    let endpoint = BoundRefresh::open().ok_or("panel endpoint unavailable")?;
    let previous = endpoint.probe().ok_or("current panel mode unavailable; no write")?;
    switch_refresh(previous, rate, &mut |next| endpoint.apply(next), &mut || endpoint.probe())
        .map(|_| ()).map_err(|_| "panel refresh not confirmed")

}

/// Persisted global baseline refresh rate plus optional per-game `AppId` overrides
/// (`$XDG_CONFIG_HOME/aurora/panel_refresh.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PanelRefreshConfig {
    pub baseline: OdinRefreshRate,
    pub per_game: BTreeMap<u32, OdinRefreshRate>,
}

impl Default for PanelRefreshConfig {
    fn default() -> Self {
        Self {
            baseline: ODIN3_LAUNCHER_BASELINE_RATE,
            per_game: BTreeMap::new(),
        }
    }
}

/// Target scope for a unified panel refresh update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelRefreshScope {
    /// Global launcher baseline (`panel_refresh.json` `baseline`).
    Global,
    /// Per-game override (`panel_refresh.json` `per_game[app_id]`).
    PerGame(u32),
}

/// Requested panel refresh mode from QAM / Performance Profile controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelRefreshRequest {
    /// Automatic: restores [`ODIN3_LAUNCHER_BASELINE_RATE`] (120 Hz) for Global,
    /// or clears the per-game override and follows the saved baseline for PerGame.
    Auto,
    /// Explicit discrete panel refresh rate (`60 Hz` or `120 Hz`).
    Explicit(OdinRefreshRate),
}

/// Verified outcome of a panel refresh switch and/or persistence operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PanelRefreshReceipt {
    /// Effective discrete refresh rate resolved for the scope (`60 Hz` or `120 Hz`).
    pub target: OdinRefreshRate,
    /// Live `DSI-1` refresh rate confirmed via readback, if hardware switching ran.
    pub observed_live: Option<OdinRefreshRate>,
    /// Whether `panel_refresh.json` was atomically written and verified via disk readback.
    pub persisted: bool,
}

/// Explicit, non-swallowed error returned when applying or persisting panel refresh settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PanelRefreshError {
    /// Per-game refresh override was requested with invalid `AppId(0)`.
    InvalidAppId,
    /// Global `PanelRefreshStore` mutex was poisoned.
    StoreLockPoisoned,
    /// Atomic write or disk readback verification of `panel_refresh.json` failed.
    PersistFailed(String),
    /// Compositor (`swaymsg` / `kscreen-doctor`) failed or rejected the mode command.
    ApplyFailed(&'static str),
    /// Live `DSI-1` probe did not confirm the requested refresh rate after applying.
    ReadbackMismatch {
        requested: OdinRefreshRate,
        observed: Option<OdinRefreshRate>,
    },
}

impl fmt::Display for PanelRefreshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAppId => write!(f, "invalid AppId 0 for per-game panel refresh override"),
            Self::StoreLockPoisoned => write!(f, "panel refresh store lock poisoned"),
            Self::PersistFailed(detail) => write!(f, "failed to persist panel_refresh.json: {detail}"),
            Self::ApplyFailed(detail) => write!(f, "failed to apply DSI-1 refresh rate: {detail}"),
            Self::ReadbackMismatch { requested, observed } => match observed {
                Some(live) => write!(
                    f,
                    "DSI-1 refresh readback mismatch: requested {requested}, observed {live}"
                ),
                None => write!(
                    f,
                    "DSI-1 refresh readback unavailable after requesting {requested}"
                ),
            },
        }
    }
}

impl std::error::Error for PanelRefreshError {}

/// Process-wide persisted panel refresh store shared between QAM, Settings,
/// and post-wake reconciliation.
#[derive(Clone, Debug)]
pub(crate) struct PanelRefreshStore {
    path: PathBuf,
    config: PanelRefreshConfig,
    baseline_user_modified: bool,
    #[cfg(any(test, target_os = "linux"))]
    last_active_app: Option<u32>,
}

static PANEL_REFRESH_STORE: OnceLock<Mutex<PanelRefreshStore>> = OnceLock::new();
static REFRESH_APPLY_LOCK: Mutex<()> = Mutex::new(());

// The independent internal resolution preview uses the same panel as this
// writer, not the refresh preference. Hold a nonblocking exclusive lease
// across the authenticated supervisor review; do not edit baseline/overrides.
#[cfg(all(target_os="linux",target_arch="aarch64"))]
static INTERNAL_RESOLUTION_LEASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(crate) struct InternalResolutionLease(());
#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl Drop for InternalResolutionLease {
    fn drop(&mut self) { INTERNAL_RESOLUTION_LEASE.store(false, Ordering::Release); }
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(crate) fn try_internal_resolution_lease() -> Option<InternalResolutionLease> {
    let _writer = REFRESH_APPLY_LOCK.try_lock().ok()?;
    INTERNAL_RESOLUTION_LEASE.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).ok()?;
    Some(InternalResolutionLease(()))
}
fn internal_resolution_leased() -> bool {
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    { INTERNAL_RESOLUTION_LEASE.load(Ordering::Acquire) }
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    { false }
}
#[cfg(target_os="linux")]
fn poll_internal_resolution_lease() -> bool {
    #[cfg(target_arch="aarch64")]
    if internal_resolution_leased() {
        let _ = crate::odin_sway::output_mode::internal::refresh_conflict();
    }
    internal_resolution_leased()
}
#[cfg(target_os = "linux")]
static ACTIVE_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveRefreshRequest {
    app: Option<u32>,
    generation: u64,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPanelResume {
    app: Option<u32>,
    target: OdinRefreshRate,
    generation: u64,
    attempted_ticket: Option<u64>,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum RefreshAttemptOutcome {
    Applied(OdinRefreshRate),
    Superseded,
    Failed {
        target: OdinRefreshRate,
        observed_scope: Option<SwayPanelScope>,
        panel_absent: bool,
    },
}

// At most one worker (including its wait for the manual writer) and one
// replaceable pending context. No queue of threads waiting REFRESH_APPLY_LOCK.
// A failed latest target binds to at most one attempt per distinct verifiable
// DSI-1 return epoch; never loop-retry on the same ticket or continuous scope.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct ActiveRefreshQueue {
    latest: Option<ActiveRefreshRequest>,
    latest_ticket: Option<u64>,
    in_flight: Option<ActiveRefreshRequest>,
    in_flight_ticket: Option<u64>,
    in_flight_panel_epoch: (u64, bool),
    running: bool,
    pending_resume: Option<PendingPanelResume>,
    panel_scope: Option<SwayPanelScope>,
    panel_ticket: u64,
    // Settings-only observed compositor identity/topology. Do not mint an
    // automatic undock retry merely because another connector changed.
    settings_owner: Option<SettingsPanelOwner>,
    settings_epoch: u64,
}

#[cfg(any(test, target_os = "linux"))]
impl ActiveRefreshQueue {
    fn submit(&mut self, request: ActiveRefreshRequest) {
        self.latest = Some(request);
        self.latest_ticket = None;
        // A newer active-game transition immediately retires any older failed
        // context so stale undock recovery can never apply an obsolete target.
        self.pending_resume = None;
    }
    fn submit_resume(&mut self, request: ActiveRefreshRequest, ticket: u64) {
        self.latest = Some(request);
        self.latest_ticket = Some(ticket);
        if let Some(pending) = self.pending_resume.as_mut() {
            pending.attempted_ticket = Some(ticket);
            pending.generation = request.generation;
        }
    }
    fn clear_pending_resume(&mut self) {
        self.pending_resume = None;
    }
    fn reserve_worker(&mut self) -> bool {
        if self.running || self.latest.is_none() { return false; }
        self.running = true;
        true
    }
    fn next(&mut self) -> Option<ActiveRefreshRequest> {
        if let Some(request) = self.latest.take() {
            self.in_flight = Some(request);
            self.in_flight_ticket = self.latest_ticket.take();
            self.in_flight_panel_epoch = (self.panel_ticket, self.panel_scope.is_some());
            return Some(request);
        }
        self.in_flight = None;
        self.in_flight_ticket = None;
        self.running = false;
        None
    }
    fn spawn_failed(&mut self) {
        self.running = false;
        self.in_flight = None;
        self.in_flight_ticket = None;
    }
    /// Advance the verifiable internal-panel return epoch only when `DSI-1`
    /// transitions from absent/unverified to verified or changes its exact
    /// Sway scope. Repeated observations of the same continuous scope reuse
    /// the same ticket and never trigger another write.
    fn observe_panel_scope(&mut self, observed: Option<SwayPanelScope>) -> Option<u64> {
        let Some(scope) = observed else {
            self.panel_scope = None;
            return None;
        };
        if self.panel_scope.as_ref() != Some(&scope) {
            self.panel_scope = Some(scope);
            self.panel_ticket = self.panel_ticket.wrapping_add(1);
            if self.panel_ticket == 0 {
                self.panel_ticket = 1;
            }
        }
        Some(self.panel_ticket)
    }
    fn observe_settings_owner(&mut self, owner: Option<SettingsPanelOwner>) {
        if self.settings_owner != owner {
            self.settings_owner = owner;
            self.settings_epoch = self.settings_epoch.wrapping_add(1);
        }
    }

    fn current_panel_ticket(&self, ticket: u64) -> bool {
        ticket != 0 && self.panel_scope.is_some() && self.panel_ticket == ticket
    }

    // Normal game transitions bind on their first live read. An undock retry
    // instead belongs to the particular witnessed return that scheduled it.
    fn return_witness(&self, request: ActiveRefreshRequest) -> Result<Option<(u64, SwayPanelScope)>, ()> {
        if self.in_flight != Some(request) { return Err(()); }
        let Some(ticket) = self.in_flight_ticket else { return Ok(None); };
        if !self.current_panel_ticket(ticket) { return Err(()); }
        self.panel_scope.clone().map(|scope| Some((ticket, scope))).ok_or(())
    }

    fn finish_attempt(&mut self, request: ActiveRefreshRequest, outcome: RefreshAttemptOutcome) {
        // A late completion is not a new observation of the current panel.
        if self.in_flight != Some(request) { return; }
        self.in_flight = None;
        let ticket = self.in_flight_ticket.take();
        if self.latest.is_some() || ticket.is_some_and(|t| !self.current_panel_ticket(t)) {
            return;
        }
        // Keep the consumed ticket. Only fresh topology telemetry may mint
        // another one; a failed worker read must not manufacture an unplug.
        if ticket.is_some() && matches!(outcome, RefreshAttemptOutcome::Failed { .. }) {
            return;
        }
        match outcome {
            RefreshAttemptOutcome::Applied(_) | RefreshAttemptOutcome::Superseded => {
                if self.pending_resume.is_some_and(|pending| pending.generation <= request.generation) {
                    self.pending_resume = None;
                }
            }
            RefreshAttemptOutcome::Failed { target, observed_scope, panel_absent } => {
                let attempted_ticket = if self.in_flight_panel_epoch
                    != (self.panel_ticket, self.panel_scope.is_some())
                {
                    // A regular game/idle worker has no return ticket. If
                    // independent telemetry changed topology while it was in
                    // flight, its failure cannot replace that evidence. Leave
                    // the latest target pending for the witnessed panel.
                    None
                } else if let Some(scope) = observed_scope {
                    // DSI-1 was present on this exact scope: bind to its ticket so
                    // observing the same scope again never loops.
                    self.observe_panel_scope(Some(scope)).or(ticket)
                } else if panel_absent {
                    // DSI-1 was absent or lost mid-attempt: retire presence so a
                    // genuine future return mints a fresh ticket, while retaining
                    // any already-attempted ticket so that ticket cannot replay.
                    self.panel_scope = None;
                    ticket
                } else {
                    // Deferred without proving panel absence (e.g. resolution lease
                    // held): keep current panel_scope so the same ticket never loops.
                    ticket.or((self.panel_ticket != 0).then_some(self.panel_ticket))
                };
                self.pending_resume = Some(PendingPanelResume {
                    app: request.app,
                    target,
                    generation: request.generation,
                    attempted_ticket,
                });
            }
        }
    }
    fn queue_resume_for_ticket(
        &mut self,
        active_app: Option<u32>,
        expected_target: OdinRefreshRate,
        ticket: u64,
        next_generation: impl FnOnce() -> u64,
    ) -> Option<ActiveRefreshRequest> {
        if !self.current_panel_ticket(ticket) || self.latest.is_some() || self.in_flight.is_some() {
            return None;
        }
        let pending = self.pending_resume?;
        if pending.app != active_app || pending.target != expected_target {
            return None;
        }
        if pending.attempted_ticket == Some(ticket) {
            return None;
        }
        let request = ActiveRefreshRequest {
            app: active_app,
            generation: next_generation(),
        };
        self.submit_resume(request, ticket);
        Some(request)
    }
}

#[cfg(target_os = "linux")]
static ACTIVE_REFRESH_QUEUE: Mutex<ActiveRefreshQueue> = Mutex::new(ActiveRefreshQueue {
    latest: None,
    latest_ticket: None,
    in_flight: None,
    in_flight_ticket: None,
    in_flight_panel_epoch: (0, false),
    running: false,
    pending_resume: None,
    panel_scope: None,
    panel_ticket: 0,
    settings_owner: None,
    settings_epoch: 0,
});

#[cfg(target_os = "linux")]
static LAST_AUTO_REFRESH_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

#[cfg(target_os = "linux")]
pub(crate) fn last_auto_refresh_at() -> Option<std::time::Instant> {
    *LAST_AUTO_REFRESH_AT.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(target_os = "linux")]
pub(crate) fn auto_refresh_running() -> bool {
    ACTIVE_REFRESH_QUEUE.lock().is_ok_and(|queue| queue.running)
}

#[cfg(test)]
fn drain_active_refresh_queue(queue: &Mutex<ActiveRefreshQueue>, mut reconcile: impl FnMut(ActiveRefreshRequest)) {
    drain_active_refresh_queue_with_outcomes(queue, |request| {
        reconcile(request);
        RefreshAttemptOutcome::Superseded
    });
}

#[cfg(any(test, target_os = "linux"))]
fn drain_active_refresh_queue_with_outcomes(
    queue: &Mutex<ActiveRefreshQueue>,
    mut reconcile: impl FnMut(ActiveRefreshRequest) -> RefreshAttemptOutcome,
) {
    let mut completed: Option<(ActiveRefreshRequest, RefreshAttemptOutcome)> = None;
    loop {
        // Record the prior outcome and retire the worker atomically with
        // observing an empty queue. No lost transition or stale retry at exit.
        let next = {
            let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((done, outcome)) = completed.take() {
                guard.finish_attempt(done, outcome);
            }
            guard.next()
        };
        let Some(request) = next else { return; };
        // Never hold the queue lock during a compositor read, writer wait or
        // store access. A new game can replace the pending context at any time.
        let outcome = reconcile(request);
        completed = Some((request, outcome));
    }
}

fn open_unique_temp(dir: &Path, base_name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{base_name}.{pid}-{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary file for panel_refresh.json",
    ))
}

fn save_json_atomic(path: &Path, json: &str) -> Result<(), std::io::Error> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
    })?;
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink panel_refresh.json",
        ));
    }
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(PANEL_REFRESH_FILENAME);
    let (mut file, tmp) = open_unique_temp(dir, base_name)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        if let Err(rm_err) = std::fs::remove_file(&tmp) {
            tracing::warn!(
                path = %tmp.display(),
                error = %rm_err,
                "failed to clean up temporary panel_refresh file"
            );
        }
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        if let Err(rm_err) = std::fs::remove_file(&tmp) {
            tracing::warn!(
                path = %tmp.display(),
                error = %rm_err,
                "failed to clean up temporary panel_refresh file"
            );
        }
        return Err(err);
    }
    Ok(())
}

/// Read and parse `panel_refresh.json` safely, rejecting symlinks, non-files, and oversized payloads.
pub(crate) fn read_config_from_path(path: &Path) -> Result<PanelRefreshConfig, std::io::Error> {
    use std::io::{Error, ErrorKind};
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PANEL_REFRESH_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "unsafe or oversized panel_refresh.json",
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(16 * 1024));
    std::fs::File::open(path)?
        .take(MAX_PANEL_REFRESH_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PANEL_REFRESH_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "oversized panel_refresh.json",
        ));
    }
    serde_json::from_slice::<PanelRefreshConfig>(&bytes)
        .map_err(|err| Error::new(ErrorKind::InvalidData, err))
}

fn save_config_verified(path: &Path, config: &PanelRefreshConfig) -> Result<(), std::io::Error> {
    let mut json = serde_json::to_string_pretty(config)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    json.push('\n');
    save_json_atomic(path, &json)?;
    let readback = read_config_from_path(path)?;
    if readback != *config {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "persisted panel_refresh.json readback mismatch",
        ));
    }
    Ok(())
}

fn plan_config_update(
    current: &PanelRefreshConfig,
    scope: PanelRefreshScope,
    request: PanelRefreshRequest,
) -> Result<(PanelRefreshConfig, OdinRefreshRate), PanelRefreshError> {
    let mut next = current.clone();
    let target = match (scope, request) {
        (PanelRefreshScope::Global, PanelRefreshRequest::Auto) => {
            next.baseline = ODIN3_LAUNCHER_BASELINE_RATE;
            next.baseline
        }
        (PanelRefreshScope::Global, PanelRefreshRequest::Explicit(rate)) => {
            next.baseline = rate;
            rate
        }
        (PanelRefreshScope::PerGame(0), _) => {
            return Err(PanelRefreshError::InvalidAppId);
        }
        (PanelRefreshScope::PerGame(app_id), PanelRefreshRequest::Auto) => {
            next.per_game.remove(&app_id);
            next.baseline
        }
        (PanelRefreshScope::PerGame(app_id), PanelRefreshRequest::Explicit(rate)) => {
            next.per_game.insert(app_id, rate);
            rate
        }
    };
    Ok((next, target))
}

fn apply_platform_refresh_rate(rate: OdinRefreshRate) -> Result<(), &'static str> {
    #[cfg(target_os = "linux")]
    {
        KScreenDoctorRefreshApplier::odin3().apply_rate(rate)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = rate;
        Err("panel refresh switching is only supported on Linux")
    }
}

// Return a verified rollback only if the old mode is observed again.
// A missing readback may indicate a write took effect. The bound endpoint
// itself must still be the same one before a rollback command can be sent.
fn restore_refresh(
    previous: OdinRefreshRate,
    apply: &mut impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
    probe: &mut impl FnMut() -> Option<OdinRefreshRate>,
) -> bool {
    // A single old reply can be a delayed observation during the prior
    // switch. Verify an adjacent fresh sample before claiming restoration.
    if probe() == Some(previous) && probe() == Some(previous) { return true; }
    let _ = apply(previous);
    probe() == Some(previous) && probe() == Some(previous)
}

fn switch_refresh(
    previous: OdinRefreshRate, target: OdinRefreshRate,
    apply: &mut impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
    probe: &mut impl FnMut() -> Option<OdinRefreshRate>,
) -> Result<OdinRefreshRate, PanelRefreshError> {
    // Before either a no-op receipt or a mode command, confirm the original
    // mode still belongs to this live endpoint. A stale original is not a
    // rollback target; this path has not issued a write.
    if probe() != Some(previous) {
        return Err(PanelRefreshError::ApplyFailed(
            "current panel mode changed or is unavailable; no write",
        ));
    }
    if previous == target {
        return Ok(target);
    }
    let result = apply(target);
    let mut observed = probe();
    // A positive setter reply is not a stable mode witness: a transient
    // target report can be followed by the old timing or a retired scope.
    // Validate exactly one adjacent fresh observation (no sleep, retries,
    // or timeout extension). The existing bound endpoint/roster fence
    // remains responsible for exact timing, rotation, and owner identity.
    if result.is_ok() && observed == Some(target) {
        observed = probe();
        if observed == Some(target) { return Ok(target); }
    }
    if !restore_refresh(previous, apply, probe) {
        return Err(PanelRefreshError::ApplyFailed("refresh change failed; previous mode could not be verified"));
    }
    match result {
        Err(detail) => Err(PanelRefreshError::ApplyFailed(detail)),
        Ok(()) => Err(PanelRefreshError::ReadbackMismatch { requested: target, observed }),
    }
}

fn apply_and_persist_candidate(
    path: &Path,
    current: &PanelRefreshConfig,
    scope: PanelRefreshScope,
    request: PanelRefreshRequest,
    apply_hardware: bool,
    apply_fn: impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
    probe_fn: impl FnMut() -> Option<OdinRefreshRate>,
    still_current: impl Fn() -> bool,
) -> Result<(PanelRefreshConfig, PanelRefreshReceipt), PanelRefreshError> {
    apply_and_persist_candidate_using(path, current, scope, request, apply_hardware,
        apply_fn, probe_fn, still_current, save_config_verified)
}

fn apply_and_persist_candidate_using(
    path: &Path, current: &PanelRefreshConfig, scope: PanelRefreshScope, request: PanelRefreshRequest,
    apply_hardware: bool, mut apply_fn: impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
    mut probe_fn: impl FnMut() -> Option<OdinRefreshRate>, still_current: impl Fn() -> bool,
    save: impl FnOnce(&Path, &PanelRefreshConfig) -> std::io::Result<()>,
) -> Result<(PanelRefreshConfig, PanelRefreshReceipt), PanelRefreshError> {
    let (candidate, target) = plan_config_update(current, scope, request)?;
    if !still_current() { return Err(PanelRefreshError::ApplyFailed("refresh selection superseded")); }
    // A checked manual request (including QAM Retry) must retain its
    // original selection fence through both probes and every setter, even
    // a conditional rollback. Revocation is not a new authorization to
    // restore the previous rate on a potentially different live context.
    let attempted = std::cell::Cell::new(false);
    let mut apply_current = |rate| {
        if !still_current() { return Err("refresh selection superseded"); }
        attempted.set(true);
        apply_fn(rate)
    };
    let mut probe_current = || {
        if !still_current() { return None; }
        let observed = probe_fn();
        if still_current() { observed } else { None }
    };
    let superseded = || PanelRefreshError::ApplyFailed(if attempted.get() {
        "refresh superseded; previous mode could not be verified"
    } else { "refresh selection superseded" });
    let mut switched_from = None;
    let observed_live = if apply_hardware {
        let previous = probe_current();
        if !still_current() { return Err(superseded()); }
        let previous = previous.ok_or(PanelRefreshError::ApplyFailed("current panel mode unavailable; no write"))?;
        let result = switch_refresh(previous, target, &mut apply_current, &mut probe_current);
        if !still_current() { return Err(superseded()); }
        let observed = result?;
        if previous != target { switched_from = Some(previous); }
        Some(observed)
    } else { None };
    if !still_current() { return Err(superseded()); }

    if let Err(err) = save(path, &candidate) {
        let mut detail = err.to_string();
        if let Some(prev) = switched_from {
            if !restore_refresh(prev, &mut apply_current, &mut probe_current) {
                detail.push_str("; hardware rollback could not be confirmed");
            }
        }
        return Err(PanelRefreshError::PersistFailed(detail));
    }

    Ok((
        candidate,
        PanelRefreshReceipt {
            target,
            observed_live,
            persisted: true,
        },
    ))
}

#[cfg(any(test, target_os = "linux"))]
fn plasma_refresh_allowed(explicit_sway: bool, managed_odin: bool, kde: bool) -> bool {
    !explicit_sway && !managed_odin && kde
}

#[cfg(target_os = "linux")]
struct BoundRefresh {
    path: Option<PathBuf>,
    stamp: Option<(u64, u64)>,
    sway_scope: SwayRefreshFence,
}
#[cfg(target_os = "linux")]
impl BoundRefresh {
    fn stamp(path: &Path) -> Option<(u64, u64)> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let m = std::fs::symlink_metadata(path).ok()?;
        (m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() })
            .then_some((m.dev(), m.ino()))
    }
    fn plasma_session() -> bool {
        plasma_refresh_allowed(std::env::var_os("SWAYSOCK").is_some(),
            std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1"),
            std::env::var_os("KDE_FULL_SESSION").is_some())
    }
    fn open() -> Option<Self> {
        if let Some(path) = resolve_swaysock() {
            let stamp = Self::stamp(&path)?;
            let uid = unsafe { libc::geteuid() };
            let pid = parse_sway_ipc_socket_pid(path.file_name()?.to_str()?, uid)?;
            if !is_live_sway_ipc_socket(&path, uid, pid) { return None; }
            return Some(Self {
                path: Some(path), stamp: Some(stamp), sway_scope: SwayRefreshFence::default(),
            });
        }
        // Preserve the existing nonmanaged Plasma path only. Never switch
        // compositor after a managed Sway socket disappears.
        Self::plasma_session()
            .then_some(Self { path: None, stamp: None, sway_scope: SwayRefreshFence::default() })
    }
    fn valid(&self) -> bool {
        match &self.path {
            Some(path) => resolve_swaysock().as_ref() == Some(path)
                && Self::stamp(path) == self.stamp
                && parse_sway_ipc_socket_pid(path.file_name().and_then(|n| n.to_str()).unwrap_or(""), unsafe { libc::geteuid() })
                    .is_some_and(|pid| is_live_sway_ipc_socket(path, unsafe { libc::geteuid() }, pid)),
            None => Self::plasma_session() && resolve_swaysock().is_none(),
        }
    }
    fn sway_sample(&self, path: &Path, current: &impl Fn() -> bool) -> Option<SwayPanelReadback> {
        if self.sway_scope.retired.get() { return None; }
        self.sway_scope.accept((|| {
            if !current() || !self.valid() { return None; }
            let out = bounded_refresh_output_while(
                &mut build_sway_get_outputs_command(&resolve_swaymsg_bin(), Some(path)), current,
            ).ok()?;
            if !out.status.success() || !current() || !self.valid() { return None; }
            let outputs = serde_json::from_slice(&out.stdout).ok()?;
            SwayPanelReadback::from_outputs(&outputs)
        })())
    }

    fn probe_mhz(&self) -> Option<u32> {
        Some(self.sway_sample(self.path.as_ref()?, &|| true)?.current.mhz)
    }
    fn confirmed_scope(&self) -> Option<SwayPanelScope> {
        if self.sway_scope.retired.get() {
            return None;
        }
        self.sway_scope.first.get().and_then(|scope| scope.clone())
    }
    fn probe(&self) -> Option<OdinRefreshRate> {
        self.probe_current(&|| true)
    }
    fn probe_current(&self, current: &impl Fn() -> bool) -> Option<OdinRefreshRate> {
        match &self.path {
            // sway_sample also permanently retires the transaction if this
            // endpoint disappears, before any rollback can be attempted.
            Some(path) => self.sway_sample(path, current)?.transaction_rate(),
            None => {
                if !current() || !self.valid() { return None; }
                let rate = probe_plasma_refresh_rate_while(current);
                (current() && self.valid()).then_some(rate).flatten()
            }
        }
    }
    fn apply(&self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        self.apply_current(rate, &|| true)
    }
    fn apply_current(&self, rate: OdinRefreshRate, still_current: &impl Fn() -> bool) -> Result<(), &'static str> {
        if !still_current() { return Err("refresh context superseded"); }
        match &self.path {
            Some(path) => {
                let live = self.sway_sample(path, still_current)
                    .ok_or("panel compositor/mode identity changed")?;
                let current = || still_current() && self.valid();
                self.sway_scope.issue_with(live, rate, &current, |cmd|
                    SwayRefreshApplier::apply_command_with_socket(cmd, Some(path), &current))
            }
            None => {
                // Preserve the nonmanaged Plasma path; never switch backend
                // after the original observation or caller permit is retired.
                if self.probe_current(still_current).is_none() {
                    return Err("panel compositor/mode identity changed");
                }
                let current = || still_current() && self.valid();
                if !current() { return Err("refresh context superseded"); }
                KScreenDoctorRefreshApplier::odin3().apply_rate_current(rate, &current)
            }
        }
    }
}

/// Exact current native mode frequency, not a requested preference.
#[cfg(target_os = "linux")]
pub(crate) fn probe_native_panel_mhz() -> Option<u32> { BoundRefresh::open()?.probe_mhz() }

/// Unified, readback-verified, error-propagating entry point for persisting
/// `panel_refresh.json` and (when `apply_hardware` is true on Linux) applying
/// the discrete 60/120 Hz mode to Odin 3 `DSI-1`.
///
/// Must be called from a blocking background worker (never the UI thread).
pub(crate) fn apply_and_persist_refresh_global(
    scope: PanelRefreshScope,
    request: PanelRefreshRequest,
    apply_hardware: bool,
) -> Result<PanelRefreshReceipt, PanelRefreshError> {
    apply_and_persist_refresh_global_checked(scope, request, apply_hardware, || true)
}

pub(crate) fn apply_and_persist_refresh_global_checked(
    scope: PanelRefreshScope, request: PanelRefreshRequest, apply_hardware: bool,
    current_selection: impl Fn() -> bool,
) -> Result<PanelRefreshReceipt, PanelRefreshError> {
    apply_and_persist_settings_refresh(scope, request, apply_hardware, None, current_selection)
}

pub(crate) fn apply_and_persist_settings_refresh(
    scope: PanelRefreshScope, request: PanelRefreshRequest, apply_hardware: bool,
    reviewed: Option<&SettingsPanelTicket>, current_selection: impl Fn() -> bool,
) -> Result<PanelRefreshReceipt, PanelRefreshError> {
    #[cfg(not(target_os = "linux"))]
    if reviewed.is_some() { return Err(PanelRefreshError::ApplyFailed("reviewed panel endpoint unavailable")); }
    #[cfg(target_os="linux")]
    if apply_hardware {let _=poll_internal_resolution_lease();}
    let _writer = REFRESH_APPLY_LOCK.lock().map_err(|_| PanelRefreshError::StoreLockPoisoned)?;
    if apply_hardware && internal_resolution_leased() {
        return Err(PanelRefreshError::ApplyFailed("Internal resolution review in progress"));
    }
    let (path, current) = {
        let store = PanelRefreshStore::global().lock().map_err(|_| PanelRefreshError::StoreLockPoisoned)?;
        (store.path.clone(), store.config.clone())
    };
    let still_current = || {
        if !current_selection() { return false; }
        if !apply_hardware { return true; }
        let Ok(store) = PanelRefreshStore::global().lock() else { return false; };
        #[cfg(any(test, target_os = "linux"))]
        let active = store.last_active_app;
        #[cfg(not(any(test, target_os = "linux")))]
        let active: Option<u32> = None;
        #[cfg(target_os = "linux")]
        if active != Some(client::pads::active_game_app_id()).filter(|v| *v != 0) { return false; }
        match scope {
            PanelRefreshScope::Global => active.is_none_or(|id| !store.config.per_game.contains_key(&id)),
            PanelRefreshScope::PerGame(id) => active == Some(id),
        }
    };
    #[cfg(target_os = "linux")]
    let endpoint = if apply_hardware || reviewed.is_some() {
        let mut endpoint = BoundRefresh::open().ok_or(PanelRefreshError::ApplyFailed("panel endpoint unavailable"))?;
        if let Some(ticket) = reviewed {
            if !matches!(request, PanelRefreshRequest::Explicit(rate) if ticket.allows(rate)) {
                return Err(PanelRefreshError::ApplyFailed("reviewed panel timing unavailable"));
            }
            if endpoint.path.is_none() || endpoint.stamp != Some(ticket.socket) || !ticket.generation_current() {
                return Err(PanelRefreshError::ApplyFailed("reviewed panel origin changed; no write"));
            }
            endpoint.sway_scope.reviewed = Some(ticket.clone());
            // A settings-only save while a game is foreground still needs the
            // same reviewed endpoint; it may never turn absence into a save.
            if !apply_hardware && endpoint.probe_current(&still_current).is_none() {
                return Err(PanelRefreshError::ApplyFailed("reviewed panel origin unavailable; no save"));
            }
        }
        Some(endpoint)
    } else { None };
    #[cfg(target_os = "linux")]
    let (candidate, receipt) = apply_and_persist_candidate(
        &path, &current, scope, request, apply_hardware,
        // Do not drop the caller's seq/foreground retry permit at the
        // bounded endpoint pre-query or subprocess command boundary.
        |rate| endpoint.as_ref().ok_or("panel endpoint unavailable")?.apply_current(rate, &still_current),
        || endpoint.as_ref()?.probe_current(&still_current), &still_current,
    )?;
    #[cfg(not(target_os = "linux"))]
    let (candidate, receipt) = apply_and_persist_candidate(
        &path, &current, scope, request, apply_hardware,
        apply_platform_refresh_rate, probe_live_odin3_refresh_rate, still_current,
    )?;
    let mut store = PanelRefreshStore::global()
        .lock()
        .map_err(|_| PanelRefreshError::StoreLockPoisoned)?;
    store.commit_verified(candidate);
    #[cfg(target_os = "linux")]
    {
        let mut queue = ACTIVE_REFRESH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if apply_hardware {
            ACTIVE_REFRESH_GENERATION.fetch_add(1, Ordering::AcqRel);
            queue.clear_pending_resume();
        } else if let Some(pending) = queue.pending_resume.as_mut()
            && pending.app == store.last_active_app
        {
            pending.target = store.effective_rate(store.last_active_app);
        }
    }
    Ok(receipt)
}

impl PanelRefreshStore {
    /// Returns the process-wide singleton store backed by
    /// `$XDG_CONFIG_HOME/aurora/panel_refresh.json`.
    ///
    /// When `panel_refresh.json` does not yet exist (or is corrupt), this
    /// initializes immediately with [`ODIN3_LAUNCHER_BASELINE_RATE`] without
    /// blocking the UI thread and spawns a single detached
    /// `aurora-refresh-probe` background thread to detect the live panel rate.
    pub(crate) fn global() -> &'static Mutex<Self> {
        let mut needs_probe = false;
        let store = PANEL_REFRESH_STORE.get_or_init(|| {
            let path = client::store::config_dir().join(PANEL_REFRESH_FILENAME);
            let loaded = Self::load_or_init_from_path(path, || {
                needs_probe = true;
                None
            });
            Mutex::new(loaded)
        });
        if needs_probe {
            spawn_background_refresh_probe(store);
        }
        store
    }

    /// Load `panel_refresh.json` from `path`, or initialize from `live_probe`
    /// when absent/corrupt (falling back to [`ODIN3_LAUNCHER_BASELINE_RATE`]).
    pub(crate) fn load_or_init_from_path(
        path: PathBuf,
        live_probe: impl FnOnce() -> Option<OdinRefreshRate>,
    ) -> Self {
        let persisted = read_config_from_path(&path).ok();
        let (config, baseline_user_modified) = match persisted {
            Some(cfg) => (cfg, true),
            None => (
                PanelRefreshConfig {
                    baseline: live_probe().unwrap_or(ODIN3_LAUNCHER_BASELINE_RATE),
                    per_game: BTreeMap::new(),
                },
                false,
            ),
        };
        Self {
            path,
            config,
            baseline_user_modified,
            #[cfg(any(test, target_os = "linux"))]
            last_active_app: None,
        }
    }

    fn commit_verified(&mut self, config: PanelRefreshConfig) {
        self.config = config;
        self.baseline_user_modified = true;
    }

    /// Apply and persist a scoped refresh update against an injectable hardware
    /// backend and live readback probe (used for deterministic regression tests).
    #[cfg(test)]
    pub(crate) fn apply_and_persist_with(
        &mut self,
        scope: PanelRefreshScope,
        request: PanelRefreshRequest,
        apply_hardware: bool,
        apply_fn: impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
        probe_fn: impl FnMut() -> Option<OdinRefreshRate>,
    ) -> Result<PanelRefreshReceipt, PanelRefreshError> {
        let (candidate, receipt) = apply_and_persist_candidate(
            &self.path,
            &self.config,
            scope,
            request,
            apply_hardware,
            apply_fn,
            probe_fn,
            || true,
        )?;
        self.commit_verified(candidate);
        Ok(receipt)
    }

    /// Global launcher baseline refresh rate (`60 Hz` or `120 Hz`).
    pub(crate) fn baseline(&self) -> OdinRefreshRate {
        self.config.baseline
    }

    /// Effective refresh rate for `active_app`, honoring per-game overrides when set.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn effective_rate(&self, active_app: Option<u32>) -> OdinRefreshRate {
        active_app
            .and_then(|id| self.config.per_game.get(&id).copied())
            .unwrap_or(self.config.baseline)
    }

    /// Effective refresh rate for the most recently observed active game (or baseline).
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn current_target_rate(&self) -> OdinRefreshRate {
        self.effective_rate(self.last_active_app)
    }

    /// Persist a new global baseline refresh rate atomically with disk readback verification.
    pub(crate) fn set_baseline(&mut self, rate: OdinRefreshRate) -> Result<(), std::io::Error> {
        let mut candidate = self.config.clone();
        candidate.baseline = rate;
        save_config_verified(&self.path, &candidate)?;
        self.commit_verified(candidate);
        Ok(())
    }

    /// Apply a late-arriving detached live probe result unless the baseline was
    /// already explicitly modified via [`Self::set_baseline`] or loaded from a
    /// persisted `panel_refresh.json`.
    pub(crate) fn apply_probed_baseline(&mut self, rate: OdinRefreshRate) -> bool {
        if self.baseline_user_modified {
            return false;
        }
        self.config.baseline = rate;
        true
    }

    /// Persist a per-game refresh override for `app_id` atomically with disk readback verification.
    #[cfg(test)]
    pub(crate) fn set_game_override(
        &mut self,
        app_id: u32,
        rate: OdinRefreshRate,
    ) -> Result<(), std::io::Error> {
        if app_id == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid AppId 0 for panel refresh override",
            ));
        }
        let mut candidate = self.config.clone();
        candidate.per_game.insert(app_id, rate);
        save_config_verified(&self.path, &candidate)?;
        self.commit_verified(candidate);
        Ok(())
    }

    /// Remove a per-game refresh override for `app_id` atomically with disk readback verification.
    #[cfg(test)]
    pub(crate) fn clear_game_override(&mut self, app_id: u32) -> Result<(), std::io::Error> {
        if app_id == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid AppId 0 for panel refresh override",
            ));
        }
        let mut candidate = self.config.clone();
        candidate.per_game.remove(&app_id);
        save_config_verified(&self.path, &candidate)?;
        self.commit_verified(candidate);
        Ok(())
    }

    /// Read a per-game refresh override if present.
    #[cfg(test)]
    pub(crate) fn game_override(&self, app_id: u32) -> Option<OdinRefreshRate> {
        self.config.per_game.get(&app_id).copied()
    }

    /// Track active game transitions (`None -> Some(id)`, `Some(id) -> None`, or
    /// game switch). Returns `Some(target_rate)` whenever the effective refresh rate
    /// changes (e.g. restoring baseline `120 Hz` when a `60 Hz`-overridden game exits).
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn observe_active_game(&mut self, active_app: Option<u32>) -> Option<OdinRefreshRate> {
        let active_app = active_app.filter(|&id| id != 0);
        if self.last_active_app == active_app { return None; }
        self.last_active_app = active_app;
        // Even equal saved targets do not prove the physical mode after a
        // failed, pending or superseded previous game's switch. Every new
        // context reconciles the current effective target under the writer lock.
        Some(self.effective_rate(active_app))
    }
}

fn spawn_background_refresh_probe(store: &'static Mutex<PanelRefreshStore>) {
    if let Err(err) = std::thread::Builder::new()
        .name("aurora-refresh-probe".to_owned())
        .spawn(move || {
            if let Some(rate) = probe_live_odin3_refresh_rate() {
                let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
                guard.apply_probed_baseline(rate);
            }
        })
    {
        tracing::warn!(%err, "could not start background panel refresh probe");
    }
}

// Automatic reconciliation retains the existing switch/rollback semantics
// while the current context remains valid. After supersession even readback
// and rollback belong to the latest worker, not an old generation's setter.
#[cfg(any(test, target_os = "linux"))]
fn reconcile_refresh_target(
    target: OdinRefreshRate,
    mut apply: impl FnMut(OdinRefreshRate) -> Result<(), &'static str>,
    mut probe: impl FnMut() -> Option<OdinRefreshRate>,
    still_current: impl Fn() -> bool,
) -> Result<OdinRefreshRate, PanelRefreshError> {
    if !still_current() { return Err(PanelRefreshError::ApplyFailed("refresh context superseded")); }
    let previous = probe();
    if !still_current() { return Err(PanelRefreshError::ApplyFailed("refresh context superseded")); }
    let previous = previous.ok_or(PanelRefreshError::ApplyFailed("current panel mode unavailable; no write"))?;
    let result = switch_refresh(previous, target, &mut |rate| {
        if !still_current() { return Err("refresh context superseded"); }
        apply(rate)
    }, &mut || if still_current() { probe() } else { None });
    if !still_current() { return Err(PanelRefreshError::ApplyFailed("refresh context superseded")); }
    result
}

#[cfg(target_os = "linux")]
fn reconcile_active_refresh_request(request: ActiveRefreshRequest) -> RefreshAttemptOutcome {
    // Serialize with manual QAM switches; the actual request may have been
    // replaced while awaiting an in-flight command, so check again at entry.
    let active_app = request.app;
    let Ok(witness) = ACTIVE_REFRESH_QUEUE.lock().unwrap_or_else(|e| e.into_inner())
        .return_witness(request) else { return RefreshAttemptOutcome::Superseded; };
    let current = || ACTIVE_REFRESH_GENERATION.load(Ordering::Acquire) == request.generation
        && Some(client::pads::active_game_app_id()).filter(|id| *id != 0) == active_app
        && witness.as_ref().is_none_or(|(ticket, _)| ACTIVE_REFRESH_QUEUE.lock()
            .is_ok_and(|queue| queue.current_panel_ticket(*ticket)));
    let initial_rate = {
        let store = PanelRefreshStore::global().lock().unwrap_or_else(|e| e.into_inner());
        if store.last_active_app != active_app {
            return RefreshAttemptOutcome::Superseded;
        }
        store.effective_rate(active_app)
    };
    // Preserve the current game's 60/120 policy. The existing single worker
    // waits without holding the writer/store while the guardian retires its
    // preview, rechecking generation. No unbounded waiter/new worker.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let _writer = loop {
        if !current() { return RefreshAttemptOutcome::Superseded; }
        if std::time::Instant::now() >= until {
            return RefreshAttemptOutcome::Failed {
                target: initial_rate,
                observed_scope: None,
                panel_absent: false,
            };
        }
        if !poll_internal_resolution_lease() {
            let writer = REFRESH_APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if !internal_resolution_leased() { break writer; }
            drop(writer);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    };
    if !current() { return RefreshAttemptOutcome::Superseded; }
    let rate = {
        let store = PanelRefreshStore::global().lock().unwrap_or_else(|e| e.into_inner());
        if store.last_active_app != active_app {
            return RefreshAttemptOutcome::Superseded;
        }
        store.effective_rate(active_app)
    };
    let still_current = || current() && PanelRefreshStore::global().lock().is_ok_and(|store|
        store.effective_rate(store.last_active_app) == rate && store.last_active_app == active_app);
    if !still_current() { return RefreshAttemptOutcome::Superseded; }
    let Some(endpoint) = BoundRefresh::open() else {
        return RefreshAttemptOutcome::Failed {
            target: rate,
            observed_scope: None,
            panel_absent: true,
        };
    };
    if let Some((_, scope)) = &witness {
        // Do not rebind the old return to a new panel (or the Plasma backend)
        // even if the topology poll has not yet seen the live replacement.
        if endpoint.path.is_none() || endpoint.sway_scope.first.set(Some(scope.clone())).is_err() {
            return RefreshAttemptOutcome::Failed { target: rate, observed_scope: None, panel_absent: false };
        }
    }
    match reconcile_refresh_target(
        rate, |next| endpoint.apply_current(next, &still_current),
        || endpoint.probe_current(&still_current), &still_current,
    ) {
        Ok(applied) => {
            *LAST_AUTO_REFRESH_AT.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(std::time::Instant::now());
            tracing::info!(target_hz = applied.as_hz(), "panel refresh confirmed");
            RefreshAttemptOutcome::Applied(applied)
        }
        Err(err) => {
            tracing::warn!(%err, "panel refresh failed");
            if !still_current() {
                RefreshAttemptOutcome::Superseded
            } else {
                let observed_scope = endpoint.confirmed_scope();
                let panel_absent = observed_scope.is_none();
                RefreshAttemptOutcome::Failed {
                    target: rate,
                    observed_scope,
                    panel_absent,
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_active_refresh_worker() {
    if let Err(err) = std::thread::Builder::new()
        .name("aurora-panel-refresh".to_owned())
        .spawn(|| {
            drain_active_refresh_queue_with_outcomes(
                &ACTIVE_REFRESH_QUEUE,
                reconcile_active_refresh_request,
            )
        })
    {
        ACTIVE_REFRESH_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).spawn_failed();
        tracing::warn!(%err, "could not start panel refresh worker");
    }
}

/// Observe an active game transition and coalesce it into the latest pending
/// target, restoring the actual current baseline on exit. Only one worker
/// waits or holds the writer lock; callers never wait for compositor work.
#[cfg(target_os = "linux")]
pub(crate) fn reconcile_active_game_refresh_background(active_app: Option<u32>) {
    if client::store::preview_root().is_some()
        || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
    {
        return;
    }
    let active_app = active_app.filter(|&id| id != 0);
    let spawn = {
        let Ok(mut store) = PanelRefreshStore::global().lock() else { return; };
        // The producer updates the active-game mirror before calling us. A
        // delayed Settings/QAM/recovery observation must not invalidate the
        // actual newest pending launch/exit by replacing it with stale input.
        if Some(client::pads::active_game_app_id()).filter(|id| *id != 0) != active_app {
            return;
        }
        let from = store.last_active_app;
        let mut queue = ACTIVE_REFRESH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(expected) = store.observe_active_game(active_app) {
            // Store observation and pending replacement are ordered together.
            // A second caller cannot enqueue an older context after the newest.
            let generation = ACTIVE_REFRESH_GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            queue.submit(ActiveRefreshRequest { app: active_app, generation });
            tracing::info!(from_app = ?from, to_app = ?active_app,
                target_hz = expected.as_hz(), "panel refresh transition queued");
        }
        // Also recover a retained latest request after a failed thread spawn,
        // even when this observation is the same active game.
        queue.reserve_worker()
    };
    if spawn {
        spawn_active_refresh_worker();
    }
}

/// Observe read-only Sway `GET_OUTPUTS` telemetry to bind a previously failed
/// active-game or idle refresh target to at most one bounded reconcile on a
/// verifiable `DSI-1` return epoch. Never writes external outputs, DPMS, or
/// saved preferences, and never loops on the same ticket.
#[cfg(target_os = "linux")]
pub(crate) fn observe_panel_outputs_background(outputs: Option<&Value>) {
    if client::store::preview_root().is_some()
        || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
    {
        return;
    }
    let observed = outputs.and_then(SwayPanelReadback::from_outputs)
        .filter(|sample| sample.transaction_rate().is_some());
    let (observed_scope, settings_owner) = observed.map(|s| (s.scope, s.settings_owner)).unwrap_or_default();
    let spawn = {
        let Ok(store) = PanelRefreshStore::global().lock() else { return; };
        let active_app = Some(client::pads::active_game_app_id()).filter(|id| *id != 0);
        let mut queue = ACTIVE_REFRESH_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.observe_settings_owner(settings_owner);
        let ticket = queue.observe_panel_scope(observed_scope);
        if let Some(ticket) = ticket
            && store.last_active_app == active_app
        {
            let expected = store.effective_rate(active_app);
            if let Some(request) = queue.queue_resume_for_ticket(active_app, expected, ticket, || {
                ACTIVE_REFRESH_GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
            }) {
                tracing::info!(
                    active_app = ?request.app,
                    target_hz = expected.as_hz(),
                    return_ticket = ticket,
                    "panel refresh undock resume queued"
                );
            }
        }
        queue.reserve_worker()
    };
    if spawn {
        spawn_active_refresh_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_real_odin3_panel_calibration_json() {
        let raw = r#"{"supported": true, "saved": {"frame_len_120": null, "frame_len_60": null}, "live": {"frame_len_120": 56, "frame_len_60": 2006}, "defaults": {"frame_len_120": 56, "frame_len_60": 2006}}"#;
        let parsed = PanelCalibrationStatus::parse_json(raw).expect("real Odin 3 JSON must parse");
        assert_eq!(
            parsed,
            PanelCalibrationStatus {
                supported: true,
                saved_120: None,
                saved_60: None,
                live_120: Some(56),
                live_60: Some(2006),
            }
        );
        assert!(!parsed.has_saved_overrides());
    }

    #[test]
    fn parse_panel_calibration_empty_object_and_invalid_json() {
        let empty = PanelCalibrationStatus::parse_json("{}").expect("empty object should default");
        assert_eq!(empty, PanelCalibrationStatus::default());

        assert!(PanelCalibrationStatus::parse_json("").is_err());
        assert!(PanelCalibrationStatus::parse_json("[]").is_err());
        assert!(PanelCalibrationStatus::parse_json("{not json").is_err());
    }

    #[test]
    fn format_timing_summary_handles_factory_saved_partial_and_empty_states() {
        let factory = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: Some(56),
            live_60: Some(2006),
        };
        let factory_summary = factory
            .format_timing_summary()
            .expect("factory timing summary");
        assert_eq!(factory_summary, "120Hz 56 / 60Hz 2006");
        assert!(!factory_summary.contains("Some(") && !factory_summary.contains("None"));

        let saved_override = PanelCalibrationStatus {
            supported: true,
            saved_120: Some(60),
            saved_60: Some(2012),
            live_120: Some(56),
            live_60: Some(2006),
        };
        assert_eq!(
            saved_override.format_timing_summary().as_deref(),
            Some("120Hz 60 / 60Hz 2012")
        );

        let mixed_override = PanelCalibrationStatus {
            supported: true,
            saved_120: Some(58),
            saved_60: None,
            live_120: Some(56),
            live_60: Some(2006),
        };
        assert_eq!(
            mixed_override.format_timing_summary().as_deref(),
            Some("120Hz 58 / 60Hz 2006")
        );

        let only_120 = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: Some(56),
            live_60: None,
        };
        assert_eq!(only_120.format_timing_summary().as_deref(), Some("120Hz 56"));

        let only_60 = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: Some(2006),
            live_120: None,
            live_60: None,
        };
        assert_eq!(only_60.format_timing_summary().as_deref(), Some("60Hz 2006"));

        let all_none = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: None,
            live_60: None,
        };
        assert_eq!(all_none.format_timing_summary(), None);
    }

    #[test]
    fn m49v_auto_failure_restores_only_original_enumeration_before_fresh_manual_choice() {
        use std::cell::{Cell, RefCell};
        use serde_json::json;
        use OdinRefreshRate::{Hz60, Hz120};

        let mode = |refresh| json!({"width":1080, "height":1920, "refresh":refresh});
        let original_live = json!([{
            "name":"DSI-1","id":7,"active":true,"power":true,"transform":"90",
            "current_mode":mode(59_940),
            "modes":[mode(59_940), mode(119_880)]
        }]);
        let scope = PanelRefreshScope::PerGame(41);
        let original = PanelRefreshConfig { baseline: Hz120, per_game: [(41, Hz60), (42, Hz60)].into() };
        let path = Path::new("synthetic-never-opened");

        // A failed save happens after an exact Auto readback but before any
        // preference is published. A reordered copy of the same enumeration
        // is safe; a replacement old timing in the same Hz family is not.
        for (replace_roster, cancel) in [(false, false), (true, false), (false, true)] {
            let live = RefCell::new(original_live.clone());
            let authorized = Cell::new(true);
            let changes = RefCell::new(Vec::new());
            let saved = RefCell::new(original.clone());
            let fence = SwayRefreshFence::default();
            let observe = |fence: &SwayRefreshFence| {
                fence.accept(SwayPanelReadback::from_outputs(&live.borrow()))
            };
            let apply = |fence: &SwayRefreshFence, rate| {
                let target = observe(fence).and_then(|sample| sample.refresh_target(rate))
                    .ok_or("synthetic enumeration unavailable")?;
                changes.borrow_mut().push(target.mhz);
                live.borrow_mut()[0]["current_mode"] = mode(target.mhz);
                Ok(())
            };
            let failed = apply_and_persist_candidate_using(
                path, &original, scope, PanelRefreshRequest::Auto, true,
                |rate| apply(&fence, rate), || observe(&fence)?.transaction_rate(),
                || authorized.get(),
                |_, candidate| {
                    assert_eq!(candidate.baseline, Hz120);
                    assert_eq!(candidate.per_game, [(42, Hz60)].into());
                    assert_eq!(observed_native_panel_mhz(&live.borrow()), Some(119_880));
                    let mut rows = live.borrow_mut();
                    rows[0]["modes"].as_array_mut().unwrap().reverse();
                    if replace_roster { rows[0]["modes"][1] = mode(60_000); }
                    if cancel { authorized.set(false); }
                    Err(std::io::Error::other("synthetic save failed"))
                },
            ).unwrap_err();
            assert_eq!(failed, PanelRefreshError::PersistFailed(
                if replace_roster || cancel {
                    "synthetic save failed; hardware rollback could not be confirmed"
                } else {
                    "synthetic save failed"
                }.into()
            ));
            assert_eq!(*saved.borrow(), original);
            if replace_roster || cancel {
                assert_eq!(&*changes.borrow(), &[119_880]);
                assert_eq!(observed_native_panel_mhz(&live.borrow()), Some(119_880));
            } else {
                assert_eq!(&*changes.borrow(), &[119_880, 59_940]);
                assert_eq!(observed_native_panel_mhz(&live.borrow()), Some(59_940));
            }

            // A new explicit review is allowed to select the exact mode that
            // *its own* live enumeration supplies. It must not assume either
            // the failed Auto preference or prior physical timing survived.
            let ticket = SettingsPanelTicket::fixture(&live.borrow(), 2, 3).unwrap();
            let fresh = SwayRefreshFence { reviewed: Some(ticket), ..Default::default() };
            let selected = if replace_roster || cancel { Hz60 } else { Hz120 };
            let exact = if replace_roster { 60_000 } else if cancel { 59_940 } else { 119_880 };
            let (candidate, verified) = apply_and_persist_candidate_using(
                path, &original, scope, PanelRefreshRequest::Explicit(selected), true,
                |rate| {
                    // The callback stands in for the already-admitted setter;
                    // an actual output command is never built or executed.
                    let output = observe(&fresh).ok_or("synthetic review unavailable")?;
                    let target = output.refresh_target(rate).ok_or("synthetic mode unavailable")?;
                    fresh.issued.set(true);
                    changes.borrow_mut().push(target.mhz);
                    live.borrow_mut()[0]["current_mode"] = mode(target.mhz);
                    Ok(())
                },
                || observe(&fresh)?.transaction_rate(), || true,
                |_, proposed| { *saved.borrow_mut() = proposed.clone(); Ok(()) },
            ).unwrap();
            assert_eq!(observed_native_panel_mhz(&live.borrow()), Some(exact));
            assert_eq!(changes.borrow().last(), Some(&exact));
            assert_eq!(candidate.per_game, [(41, selected), (42, Hz60)].into());
            assert_eq!(*saved.borrow(), candidate);
            assert_eq!(verified, PanelRefreshReceipt { target: selected, observed_live: Some(selected), persisted: true });
        }
    }

    #[test]
    fn w51_panel_readback_rejects_invalid_power_and_inactive_twins() {
        let panel = serde_json::json!({"name":"DSI-1","active":true,
            "current_mode":{"width":1080,"height":1920,"refresh":120088}});
        let parse = |rows: Value| parse_sway_get_outputs_mhz(&rows.to_string(), ODIN3_SWAY_OUTPUT);
        assert_eq!(parse(serde_json::json!([panel, {"name":"DP-1","active":true}])), Some(120088));
        assert_eq!(parse(serde_json::json!([panel, {"name":"DSI-1","active":false}])), None);
        for power in [Value::Null, Value::Bool(false), Value::String("false".into())] {
            let mut invalid = panel.clone();
            invalid["power"] = power;
            assert_eq!(parse(serde_json::json!([invalid])), None);
        }
    }

    fn m57m_refresh_pick_fixture(rotation: &str) -> Value {
        use serde_json::json;
        let mode = |w, h, mhz| json!({"width": w, "height": h, "refresh": mhz});
        json!([
            {
                "name": "DP-1", "id": 23, "active": true, "power": true,
                "non_desktop": false, "model": "Same name", "transform": "normal",
                "current_mode": mode(1080, 1920, 60_000),
                "modes": [mode(1080, 1920, 60_000), mode(1080, 1920, 59_940),
                    mode(1080, 1920, 119_880), mode(1080, 1920, 120_000)]
            },
            {
                "name": "DSI-1", "id": 17, "active": true, "power": true,
                "non_desktop": false, "model": "Same name", "transform": rotation,
                "current_mode": mode(1080, 1920, 60_090),
                "modes": [mode(1080, 1920, 60_090), mode(1920, 1080, 120_000),
                    mode(1080, 1920, 119_880)]
            }
        ])
    }

    #[test]
    fn m57m_refresh_pick_reordered_rotated_panel_keeps_only_its_exact_modes() {
        use OdinRefreshRate::{Hz60, Hz120};

        for rotation in ["90", "flipped-270"] {
            let mut outputs = m57m_refresh_pick_fixture(rotation);
            assert_eq!(observed_native_panel_mhz(&outputs), Some(60_090));
            let ticket = SettingsPanelTicket::fixture(&outputs, 7, 1).unwrap();
            assert_eq!(ticket.mhz(), 60_090);
            assert!(ticket.allows(Hz60) && ticket.allows(Hz120));
            // A rotated logical size and the peer's equal raw raster do not
            // make their 120.000 Hz modes eligible for the panel's 120 Hz row.
            assert_eq!(
                native_panel_oriented_pixels((1080, 1920, ticket.mhz()), Some(rotation)),
                Some((1920, 1080))
            );
            outputs.as_array_mut().unwrap().reverse();
            outputs[0]["modes"].as_array_mut().unwrap().reverse();
            outputs[1]["modes"].as_array_mut().unwrap().reverse();
            let fence = SwayRefreshFence {
                reviewed: Some(ticket.clone()),
                ..Default::default()
            };
            let ready = fence
                .accept(SwayPanelReadback::from_outputs(&outputs))
                .unwrap();
            let target = ready.refresh_target(Hz120).unwrap();
            let selected = outputs[0]["modes"][0].clone();
            fence
                .issue_with(
                    ready,
                    Hz120,
                    || true,
                    |command| {
                        assert_eq!(command, "output DSI-1 mode 1080x1920@119.880Hz");
                        outputs[0]["current_mode"] = selected;
                        Ok(())
                    },
                )
                .unwrap();
            let seen = fence
                .accept(SwayPanelReadback::from_outputs(&outputs))
                .unwrap();
            assert_eq!(seen.current, target);
            assert_eq!(seen.transaction_rate(), Some(Hz120));
            let fresh = SettingsPanelTicket::fixture(&outputs, 7, 2).unwrap();
            assert_eq!(fresh.mhz(), 119_880);
            assert!(fresh.allows(Hz60) && fresh.allows(Hz120));
            let stale = SwayRefreshFence {
                reviewed: Some(ticket),
                ..Default::default()
            };
            assert!(
                stale
                    .accept(SwayPanelReadback::from_outputs(&outputs))
                    .is_none()
            );
            assert_eq!(outputs[1]["current_mode"]["refresh"].as_u64(), Some(60_000));
        }
    }

    #[test]
    fn m57m_refresh_pick_ambiguous_or_absent_panel_target_never_uses_peer_modes() {
        use OdinRefreshRate::{Hz60, Hz120};

        for competing in [Some(119_880), Some(120_000), None] {
            let mut rows = m57m_refresh_pick_fixture("90");
            let roster = rows[1]["modes"].as_array_mut().unwrap();
            if let Some(mhz) = competing {
                let mut mode = roster[2].clone();
                mode["refresh"] = serde_json::json!(mhz);
                roster.insert(0, mode);
            } else {
                roster.pop();
            }
            let observed = SwayPanelReadback::from_outputs(&rows).unwrap();
            let constrained = SettingsPanelTicket::fixture(&rows, 7, 1).unwrap();
            assert!(constrained.allows(Hz60) && !constrained.allows(Hz120));
            assert_eq!(observed.transaction_rate(), Some(Hz60));
            let fence = SwayRefreshFence {
                reviewed: Some(constrained),
                ..Default::default()
            };
            let live = fence.accept(Some(observed)).unwrap();
            assert_eq!(
                fence.issue_with(
                    live,
                    Hz120,
                    || true,
                    |_| panic!("ambiguous or absent mode issued")
                ),
                Err("exact same-geometry panel timing unavailable")
            );
        }
    }

    #[test]
    fn m57m_refresh_pick_post_issue_current_needs_its_own_roster_witness() {
        use OdinRefreshRate::Hz120;

        let mut rows = m57m_refresh_pick_fixture("90");
        let ticket = SettingsPanelTicket::fixture(&rows, 7, 1).unwrap();
        let fence = SwayRefreshFence {
            reviewed: Some(ticket),
            ..Default::default()
        };
        let ready = fence
            .accept(SwayPanelReadback::from_outputs(&rows))
            .unwrap();
        let target = rows[1]["modes"][2].clone();
        fence
            .issue_with(
                ready,
                Hz120,
                || true,
                |command| {
                    assert_eq!(command, "output DSI-1 mode 1080x1920@119.880Hz");
                    rows[1]["current_mode"] = target.clone();
                    Ok(())
                },
            )
            .unwrap();

        // That exact timing remains in DP-1's roster, but a temporarily
        // inconsistent DSI-1 sample cannot publish it as Current.
        rows[1]["modes"].as_array_mut().unwrap().pop();
        assert_eq!(observed_native_panel_mhz(&rows), None);
        assert_eq!(
            parse_sway_get_outputs_refresh(&rows.to_string(), ODIN3_SWAY_OUTPUT),
            None
        );
        assert!(
            fence
                .accept(SwayPanelReadback::from_outputs(&rows))
                .is_none()
        );

        rows[1]["modes"].as_array_mut().unwrap().insert(0, target);
        assert_eq!(observed_native_panel_mhz(&rows), Some(119_880));
        assert!(
            fence
                .accept(SwayPanelReadback::from_outputs(&rows))
                .is_none()
        );
        let fresh = SettingsPanelTicket::fixture(&rows, 7, 2).unwrap();
        assert_eq!(fresh.mhz(), 119_880);
        assert!(fresh.allows(Hz120));
    }

    #[test]
    fn w52_read_only_panel_timing_uses_the_exact_current_native_roster() {
        use serde_json::json;
        let panel = json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":59940},
            "modes":[{"width":1080,"height":1920,"refresh":120000},
                     {"width":1080,"height":1920,"refresh":59940}]});
        let tv = json!({"name":"DP-1","active":true,
            "current_mode":{"width":1080,"height":1920,"refresh":120000}});
        assert_eq!(observed_native_panel_mhz(&json!([tv, panel])), Some(59940));
        assert_eq!(observed_native_panel_mhz(&json!([panel])), Some(59940));
        assert_eq!(observed_native_panel_mhz(&json!([tv])), None);
        assert_eq!(
            observed_native_panel_mhz(&json!([panel, {"name":"DSI-1","active":false}])),
            None
        );
        for modes in [
            json!([{"width":1080,"height":1920,"refresh":60000}]),
            json!([{"width":1920,"height":1080,"refresh":59940}]),
            json!([]),
            Value::Null,
        ] {
            let mut stale = panel.clone();
            stale["modes"] = modes;
            assert_eq!(observed_native_panel_mhz(&json!([tv, stale])), None);
        }
        let mut dark = panel;
        dark["power"] = Value::Bool(false);
        assert_eq!(observed_native_panel_mhz(&json!([dark])), None);
    }

    #[test]
    fn w52_exact_dsi_frequency_switch_never_borrows_external_ninety_hz_or_stale_roster() {
        use serde_json::json;
        let mode=|mhz|json!({"width":1080,"height":1920,"refresh":mhz});
        let panel=|mhz,roster|json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":mode(mhz),"modes":roster});
        let external=json!({"name":"DP-1","active":true,"power":true,
            "current_mode":{"width":1920,"height":1080,"refresh":89910}});
        let roster=json!([mode(119880),mode(59940)]);
        let first=panel(119880,roster.clone());
        let changed=panel(59940,roster.clone());
        let stale=panel(59940,json!([mode(119880)]));
        let unsupported=panel(89910,json!([mode(89910)]));
        let external_only=json!([external.clone()]);
        assert_eq!(observed_native_panel_mhz(&json!([external.clone(),first])),Some(119880));
        assert_eq!(observed_native_panel_mhz(&json!([external.clone(),changed])),Some(59940));
        assert_eq!(observed_native_panel_mhz(&json!([external.clone(),stale])),None);
        assert_eq!(observed_native_panel_mhz(&external_only),None);
        assert_eq!(observed_native_panel_mhz(&json!([unsupported,external])),None);
        // A display switch is a new witness; 90Hz on another connector
        // cannot become a fabricated Odin internal manual refresh family.
        assert_eq!(parse_sway_get_outputs_refresh(&external_only.to_string(),ODIN3_SWAY_OUTPUT),None);
    }

    #[test]
    fn panel_nominal_readback_uses_the_same_native_witness_through_hotplug() {
        use serde_json::json;
        let mode = |refresh| json!({"width": 1080, "height": 1920, "refresh": refresh});
        let dsi = |refresh| json!({
            "name": "DSI-1", "model": "Same Name", "active": true, "power": true,
            "current_mode": mode(refresh), "modes": [mode(refresh)]
        });
        let external = json!({
            "name": "DP-1", "model": "Same Name", "active": true, "power": true,
            "current_mode": mode(59_940), "modes": [mode(59_940)]
        });
        let old_panel = dsi(115_486);
        let new_panel = dsi(120_088);
        let mut stale_panel = old_panel.clone();
        stale_panel["modes"] = json!([mode(120_088)]);
        let mut empty_roster = new_panel.clone();
        empty_roster["modes"] = json!([]);
        let mut inactive_twin = old_panel.clone();
        inactive_twin["active"] = json!(false);

        for (outputs, expected_mhz, expected_manual_family) in [
            (json!([external, old_panel]), Some(115_486), Some(OdinRefreshRate::Hz120)),
            (json!([external, stale_panel]), None, None),
            (json!([external]), None, None),
            (json!([]), None, None),
            (json!([empty_roster]), None, None),
            (json!([inactive_twin, new_panel]), None, None),
            (json!([new_panel]), Some(120_088), Some(OdinRefreshRate::Hz120)),
        ] {
            assert_eq!(observed_native_panel_mhz(&outputs), expected_mhz);
            assert_eq!(
                parse_sway_get_outputs_refresh(&outputs.to_string(), ODIN3_SWAY_OUTPUT),
                expected_manual_family,
            );
        }
    }

    #[test]
    fn w53_settings_panel_refresh_rejects_same_hz_new_origin_before_worker() {
        use std::cell::{Cell, RefCell};
        use serde_json::json;
        use OdinRefreshRate::{Hz60, Hz120};

        let display = |id: u64, w: u32, h: u32, rotation: &str| json!([{
            "id": id, "name": "DSI-1", "active": true, "power": true, "non_desktop": false,
            "serial": "fixture-1", "transform": rotation,
            "current_mode": {"width":w,"height":h,"refresh":60000},
            "modes": [{"width":w,"height":h,"refresh":60000},{"width":w,"height":h,"refresh":119880}]
        }]);
        let a = display(17, 1080, 1920, "90");
        let b = display(19, 720, 1280, "90");
        let original = SettingsPanelTicket::fixture(&a, 1, 2).unwrap();
        // Freeze the submitted transaction; replace raw telemetry before allowing
        // its first probe. Use the real fence, target command and save ordering.
        let run = |review: &SettingsPanelTicket, initial: &Value, expected: Option<&str>| {
            let live = RefCell::new(initial.clone());
            let issued = RefCell::new(Vec::<String>::new());
            let saves = Cell::new(0);
            let fence = SwayRefreshFence { reviewed: Some(review.clone()), ..Default::default() };
            let probe = || fence.accept(SwayPanelReadback::from_outputs(&live.borrow()));
            let result = apply_and_persist_candidate_using(
                Path::new("fixture-not-opened"), &PanelRefreshConfig { baseline: Hz60, ..Default::default() },
                PanelRefreshScope::Global, PanelRefreshRequest::Explicit(Hz120), true,
                |next| {
                    let read = probe().ok_or("unverified fixture")?;
                    fence.issue_with(read, next, || true, |cmd| {
                        issued.borrow_mut().push(cmd.to_owned());
                        let mut rows = live.borrow_mut();
                        let target = rows[0]["modes"][1].clone();
                        rows[0]["current_mode"] = target;
                        Ok(())
                    })
                }, || probe()?.transaction_rate(), || true,
                |_, proposed| {
                    assert_eq!(proposed.baseline, Hz120);
                    assert_eq!(observed_native_panel_mhz(&live.borrow()), Some(119_880));
                    saves.set(saves.get()+1);
                    Ok(())
                },
            );
            match expected {
                None => {
                    assert!(result.is_err());
                    assert!(issued.borrow().is_empty());
                    assert_eq!(saves.get(), 0);
                    assert_eq!(*live.borrow(), *initial);
                }
                Some(cmd) => {
                    let (saved, receipt) = result.unwrap();
                    assert_eq!(saved.baseline, Hz120);
                    assert_eq!(receipt.observed_live, Some(Hz120));
                    assert!(receipt.persisted);
                    assert_eq!(&*issued.borrow(), &[cmd.to_owned()]);
                    assert_eq!(saves.get(), 1);
                }
            }
        };
        let hdmi = json!([{"name":"HDMI-A-1","id":23,"active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":60000}}]);
        let mut serial = a.clone(); serial[0]["serial"] = json!("other");
        let mut peers = a.clone(); peers.as_array_mut().unwrap().push(hdmi[0].clone());
        let mut roster = a.clone(); roster[0]["modes"][1]["refresh"] = json!(120000);
        let mut exact = a.clone(); exact[0]["modes"][0]["refresh"] = json!(60090);
        exact[0]["current_mode"]["refresh"] = json!(60090);
        for changed in [&b, &hdmi, &display(17, 1080, 1920, "normal"), &display(17,720,1280,"90"),
            &display(19,1080,1920,"90"), &serial, &peers, &roster, &exact] {
            run(&original, changed, None);
        }
        // A mismatched observation retires this transaction forever, including
        // rollback, even if A returns well before the next UI frame.
        let fence = SwayRefreshFence { reviewed: Some(original.clone()), ..Default::default() };
        assert!(fence.accept(SwayPanelReadback::from_outputs(&b)).is_none());
        assert!(fence.accept(SwayPanelReadback::from_outputs(&a)).is_none());
        assert_eq!(observed_native_panel_mhz(&b), Some(60_000));
        assert_eq!(observed_native_panel_mhz(&hdmi), None);
        run(&original, &a, Some("output DSI-1 mode 1080x1920@119.880Hz"));
        run(&SettingsPanelTicket::fixture(&b, 2, 3).unwrap(), &b,
            Some("output DSI-1 mode 720x1280@119.880Hz"));
    }

    #[test]
    fn m48r_panel_settings_retire_review_when_live_dock_mode_changes_on_same_port() {
        use serde_json::json;
        let original = m48r_panel_dock_rows();
        let mut changed = original.clone();
        changed[1]["current_mode"]["refresh"] = json!(60_000);
        let initial = SwayPanelReadback::from_outputs(&original).unwrap();
        let live = SwayPanelReadback::from_outputs(&changed).unwrap();
        assert_eq!(initial.scope, live.scope, "external mode is not the internal hardware scope");
        assert_eq!(observed_native_panel_mhz(&changed), Some(60_090));

        let mut queue = ActiveRefreshQueue::default();
        let internal_epoch = queue.observe_panel_scope(initial.scope.clone());
        queue.observe_settings_owner(initial.settings_owner);
        let previous = queue.settings_epoch;
        queue.observe_settings_owner(live.settings_owner);
        assert_eq!(queue.observe_panel_scope(live.scope), internal_epoch,
            "an external timing change must not queue an automatic undock retry");
        assert_ne!(queue.settings_epoch, previous, "explicit Settings review must retire");

        let ticket = SettingsPanelTicket::fixture(&original, 1, 1).unwrap();
        let stale = SwayRefreshFence { reviewed: Some(ticket), ..Default::default() };
        assert!(stale.accept(SwayPanelReadback::from_outputs(&changed)).is_none());
        assert!(stale.accept(SwayPanelReadback::from_outputs(&original)).is_none(),
            "a late unchanged sample cannot revive the old review");

        let reopened = SwayRefreshFence {
            reviewed: SettingsPanelTicket::fixture(&changed, 1, 2),
            ..Default::default()
        };
        assert!(reopened.reviewed.is_some());
        let mut reordered = changed.clone();
        reordered.as_array_mut().unwrap().reverse();
        let ready = reopened.accept(SwayPanelReadback::from_outputs(&reordered)).unwrap();
        let mut issued = 0;
        reopened.issue_with(ready, OdinRefreshRate::Hz120, || true, |command| {
            assert_eq!(command, "output DSI-1 mode 1080x1920@119.880Hz");
            issued += 1;
            Ok(())
        }).unwrap();
        assert_eq!(issued, 1);
        // External timing evidence does not inherit the Odin panel limits.
        let mut high_hz = changed.clone();
        high_hz[1]["current_mode"]["refresh"] = json!(500_000);
        assert!(SettingsPanelTicket::fixture(&high_hz, 1, 3).is_some());
    }

    #[test]
    fn m48r_panel_settings_do_not_confirm_old_readback_after_dock_scale_changes() {
        use std::cell::{Cell, RefCell};
        use serde_json::json;
        let original = m48r_panel_dock_rows();
        let ticket = SettingsPanelTicket::fixture(&original, 1, 1).unwrap();
        let fence = SwayRefreshFence { reviewed: Some(ticket), ..Default::default() };
        let live = RefCell::new(original.clone());
        let saves = Cell::new(0);
        let writes = RefCell::new(Vec::new());
        let sample = || fence.accept(SwayPanelReadback::from_outputs(&live.borrow()));
        let result = apply_and_persist_candidate_using(
            Path::new("synthetic-never-opened"),
            &PanelRefreshConfig { baseline: OdinRefreshRate::Hz60, ..Default::default() },
            PanelRefreshScope::Global, PanelRefreshRequest::Explicit(OdinRefreshRate::Hz120), true,
            |rate| fence.issue_with(sample().ok_or("scope retired")?, rate, || true, |command| {
                writes.borrow_mut().push(command.to_owned());
                live.borrow_mut()[0]["current_mode"]["refresh"] = json!(119_880);
                live.borrow_mut()[1]["scale"] = json!(1.5);
                Ok(())
            }),
            || sample()?.transaction_rate(), || true,
            |_, _| { saves.set(saves.get() + 1); Ok(()) },
        );
        assert!(result.is_err(), "correct DSI timing is not proof of the old review after dock change");
        assert_eq!(saves.get(), 0);
        assert_eq!(*writes.borrow(), ["output DSI-1 mode 1080x1920@119.880Hz"],
            "the old review also cannot issue rollback on the new configuration");
        assert!(fence.accept(SwayPanelReadback::from_outputs(&original)).is_none());
    }

    #[test]
    fn m48r_panel_settings_do_not_reuse_same_port_after_peer_replacement() {
        use serde_json::json;
        let original = m48r_panel_dock_rows();
        let mut replacement = original.clone();
        replacement[1]["serial"] = json!("display-B");
        let ticket = SettingsPanelTicket::fixture(&original, 1, 1).unwrap();
        let fence = SwayRefreshFence { reviewed: Some(ticket), ..Default::default() };
        assert!(fence.accept(SwayPanelReadback::from_outputs(&replacement)).is_none());
        assert!(SettingsPanelTicket::fixture(&replacement, 1, 2).is_some());
        let telemetry = SwayRefreshFence::default();
        assert!(telemetry.accept(SwayPanelReadback::from_outputs(&original)).is_some());
        assert!(telemetry.accept(SwayPanelReadback::from_outputs(&replacement)).is_some());
    }

    fn m48r_panel_dock_rows() -> Value {
        use serde_json::json;
        let mode = |width, height, refresh| json!({"width": width, "height": height, "refresh": refresh});
        json!([{
            "id": 17, "name": "DSI-1", "active": true, "power": true, "non_desktop": false,
            "serial": "internal", "transform": "90", "current_mode": mode(1080, 1920, 60_090),
            "modes": [mode(1080, 1920, 60_090), mode(1080, 1920, 119_880)]
        }, {
            "id": 23, "name": "DP-1", "active": true, "power": true, "non_desktop": false,
            "serial": "display-A", "transform": "normal", "scale": 1.0, "scale_filter": "linear",
            "current_mode": mode(1920, 1080, 59_940),
            "modes": [mode(1920, 1080, 59_940), mode(1920, 1080, 60_000)]
        }])
    }

    #[test]
    fn w53_m44g_panel_readback_loss_after_ack_retires_review_until_reopened() {
        use serde_json::json;
        use std::cell::{Cell, RefCell};
        use OdinRefreshRate::{Hz120, Hz60};

        let mode = |refresh| json!({"width": 1080, "height": 1920, "refresh": refresh});
        let rows = |id, direction, mhz| json!([{
            "name": "DSI-1", "id": id, "active": true, "power": true,
            "non_desktop": false, "transform": direction, "current_mode": mode(mhz),
            "modes": [mode(60_090), mode(120_088)]
        }]);
        let original = rows(17, "90", 60_090);
        let target = rows(17, "90", 120_088);
        let reviewed = SettingsPanelTicket::fixture(&original, 1, 1).unwrap();
        let saved = PanelRefreshConfig { baseline: Hz60, ..Default::default() };
        assert_eq!(native_panel_oriented_pixels((1080, 1920, 60_090), Some("90")), Some((1920, 1080)));

        let mut missing = target.clone();
        missing[0].as_object_mut().unwrap().remove("transform");
        let unknown = rows(17, "90", 89_910);
        let replacement = rows(18, "90", 120_088);
        let rotated = rows(17, "normal", 120_088);
        // Legacy Hz telemetry does not authorize a Settings receipt or infer an axis.
        assert_eq!(observed_native_panel_mhz(&missing), Some(120_088));
        assert!(SettingsPanelTicket::fixture(&missing, 2, 2).is_none());
        assert_eq!(native_panel_oriented_pixels((1080, 1920, 120_088), None), None);
        assert_eq!(observed_native_panel_mhz(&unknown), None);
        assert_eq!(native_panel_oriented_pixels((1080, 1920, 89_910), Some("90")), None);

        for bad in [&missing, &unknown, &replacement, &rotated] {
            let live = RefCell::new(original.clone());
            let calls = RefCell::new(Vec::new());
            let saves = Cell::new(0);
            let fence = SwayRefreshFence { reviewed: Some(reviewed.clone()), ..Default::default() };
            let sample = || fence.accept(SwayPanelReadback::from_outputs(&live.borrow()));
            let receipt = apply_and_persist_candidate_using(
                Path::new("synthetic-never-opened"), &saved, PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(Hz120), true,
                |rate| {
                    fence.issue_with(sample().ok_or("scope retired")?, rate, || true, |cmd| {
                        calls.borrow_mut().push(cmd.to_owned());
                        *live.borrow_mut() = bad.clone();
                        Ok(())
                    })
                },
                || {
                    let observed = sample().and_then(|r| r.transaction_rate());
                    // A valid late report arrives after the one bad post-ACK sample.
                    if fence.issued.get() && *live.borrow() == *bad {
                        *live.borrow_mut() = target.clone();
                    }
                    observed
                },
                || true,
                |_, _| { saves.set(saves.get() + 1); Ok(()) },
            );
            assert_eq!(receipt, Err(PanelRefreshError::ApplyFailed(
                "refresh change failed; previous mode could not be verified",
            )));
            assert_eq!(*calls.borrow(), ["output DSI-1 mode 1080x1920@120.088Hz"]);
            assert_eq!(saves.get(), 0);
            assert!(fence.retired.get());
            assert!(fence.accept(SwayPanelReadback::from_outputs(&original)).is_none());
        }

        // A separate review uses the new output and direction, not the retired one.
        let reopened = rows(18, "normal", 120_088);
        let ticket = SettingsPanelTicket::fixture(&reopened, 2, 2).unwrap();
        assert_ne!(ticket, reviewed);
        assert_eq!(ticket.mhz(), 120_088);
        assert_eq!(native_panel_oriented_pixels((1080, 1920, ticket.mhz()), Some("normal")), Some((1080, 1920)));
        let fence = SwayRefreshFence { reviewed: Some(ticket), ..Default::default() };
        let live = RefCell::new(reopened);
        let sample = || fence.accept(SwayPanelReadback::from_outputs(&live.borrow()));
        let writes = Cell::new(0);
        let saves = Cell::new(0);
        let (_, receipt) = apply_and_persist_candidate_using(
            Path::new("synthetic-never-opened"), &saved, PanelRefreshScope::Global,
            PanelRefreshRequest::Explicit(Hz60), true,
            |rate| fence.issue_with(sample().unwrap(), rate, || true, |cmd| {
                assert_eq!(cmd, "output DSI-1 mode 1080x1920@60.090Hz");
                writes.set(writes.get() + 1);
                *live.borrow_mut() = rows(18, "normal", 60_090);
                Ok(())
            }),
            || sample()?.transaction_rate(), || true,
            |_, cfg| { assert_eq!(cfg.baseline, Hz60); saves.set(saves.get() + 1); Ok(()) },
        ).unwrap();
        assert_eq!(receipt, PanelRefreshReceipt { target: Hz60, observed_live: Some(Hz60), persisted: true });
        assert_eq!((writes.get(), saves.get()), (1, 1));
    }



    #[test]
    fn w52_m27i_refresh_uses_exact_same_geometry_across_transform_and_reenumeration() {
        use serde_json::json;
        let slow = json!({"width":720,"height":1280,"refresh":59940});
        let fast = json!({"width":720,"height":1280,"refresh":119880});
        let panel = |id, transform, current: &Value| json!({
            "id":id,"name":"DSI-1","active":true,"power":true,"non_desktop":false,
            "transform":transform,"current_mode":current,
            "modes":[slow, fast, {"width":1080,"height":1920,"refresh":60000},
                {"width":1280,"height":720,"refresh":60000}]
        });
        let read = |panel: Value| SwayPanelReadback::from_outputs(&json!([panel]));
        for (rotation, visible) in [("90",(1280,720)),("normal",(720,1280)),("flipped-270",(1280,720))] {
            let scope = SwayRefreshFence::default();
            let first_panel = panel(10, rotation, &fast);
            let first = scope.accept(read(first_panel.clone())).unwrap();
            assert_eq!(observed_native_panel_mhz(&json!([first_panel])), Some(119_880));
            assert_eq!(oriented_panel_pixels(first.current.geometry(), rotation), Some(visible));
            let target = first.refresh_target(OdinRefreshRate::Hz60).unwrap();
            assert_eq!(target.command(), "output DSI-1 mode 720x1280@59.940Hz");
            let confirmed = scope.accept(read(panel(10, rotation, &slow))).unwrap();
            assert_eq!(confirmed.current, target);
            assert_eq!(confirmed.refresh_target(OdinRefreshRate::Hz120).unwrap().mhz, 119_880);

            // Either a direct new head or an intervening absent observation
            // retires the existing transaction, including rollback.
            assert!(scope.accept(read(panel(11, rotation, &slow))).is_none());
            assert!(scope.accept(read(first_panel.clone())).is_none());
            let new_scope = SwayRefreshFence::default();
            assert!(new_scope.accept(read(first_panel.clone())).is_some());
            assert!(new_scope.accept(SwayPanelReadback::from_outputs(&json!([]))).is_none());
            assert!(new_scope.accept(read(first_panel)).is_none());
        }

        let scope = SwayRefreshFence::default();
        assert!(scope.accept(read(panel(10, "90", &fast))).is_some());
        assert!(scope.accept(read(panel(10, "normal", &fast))).is_none());
        assert!(scope.accept(read(panel(10, "90", &fast))).is_none());

        let mut invalid = panel(10, "unknown", &fast);
        assert!(read(invalid.clone()).is_none());
        invalid["transform"] = json!("90");
        invalid["modes"] = json!([fast, {"width":1280,"height":720,"refresh":59940}]);
        assert!(read(invalid.clone()).unwrap().refresh_target(OdinRefreshRate::Hz60).is_none());
        invalid["modes"] = json!([fast, slow, slow]);
        assert!(read(invalid.clone()).unwrap().refresh_target(OdinRefreshRate::Hz60).is_none());
        invalid["modes"] = json!([slow, {"width":1280,"height":720,"refresh":119880}]);
        assert!(read(invalid).is_none());

        let docked = json!([panel(10, "90", &fast), {"id":11,"name":"DP-1","active":true}]);
        assert!(SwayPanelReadback::from_outputs(&docked).is_none());
        assert!(SwayPanelReadback::verifiable_scope(&docked).is_none());
        let legacy = json!([{"name":"DSI-1","active":true,
            "current_mode":{"width":1080,"height":1920,"refresh":120000}}]);
        let fence = SwayRefreshFence::default();
        let read_only = fence.accept(SwayPanelReadback::from_outputs(&legacy)).unwrap();
        assert!(read_only.refresh_target(OdinRefreshRate::Hz60).is_none());
        assert!(SwayPanelReadback::verifiable_scope(&legacy).is_none());
        assert!(fence.accept(read(panel(10, "90", &fast))).is_none());

        // Verifiable scope tracks exact transform/geometry/id across undock
        // return and re-enumeration without minting duplicate tickets for the
        // same continuous DSI-1 observation.
        let mut tracker = ActiveRefreshQueue::default();
        let s10_90 = SwayPanelReadback::verifiable_scope(&json!([panel(10, "90", &fast)])).unwrap();
        let t1 = tracker.observe_panel_scope(Some(s10_90.clone())).unwrap();
        assert_eq!(tracker.observe_panel_scope(Some(s10_90.clone())), Some(t1));
        let s10_normal = SwayPanelReadback::verifiable_scope(&json!([panel(10, "normal", &fast)])).unwrap();
        let t2 = tracker.observe_panel_scope(Some(s10_normal)).unwrap();
        assert_ne!(t1, t2);
        assert_eq!(tracker.observe_panel_scope(None), None);
        let s11_90 = SwayPanelReadback::verifiable_scope(&json!([panel(11, "90", &fast)])).unwrap();
        let t3 = tracker.observe_panel_scope(Some(s11_90)).unwrap();
        assert_ne!(t2, t3);
        let s11_recheck = SwayPanelReadback::from_outputs(&json!([panel(11, "90", &fast)])).unwrap();
        assert_eq!(s11_recheck.refresh_target(OdinRefreshRate::Hz60).unwrap().command(),
            "output DSI-1 mode 720x1280@59.940Hz");
    }

    #[test]
    fn build_sway_output_mode_cmd_formats_and_validates() {
        assert_eq!(
            build_sway_output_mode_cmd("DSI-1", 1080, 1920, 60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );
        assert_eq!(
            build_odin3_sway_mode_cmd(OdinRefreshRate::Hz120),
            "output DSI-1 mode 1080x1920@120Hz"
        );
        assert_eq!(
            SwayRefreshApplier::odin3().command_for(OdinRefreshRate::Hz60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );

        assert!(build_sway_output_mode_cmd("", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("-DSI-1", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1; exec sh", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 0, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 1080, 1920, 481).is_err());
    }

    #[test]
    fn w52_m28k_resume_fallback_requires_one_enabled_plasma_panel() {
        // No environment mutation, compositor, device, or commands.
        for sway in [false, true] {
            for managed in [false, true] {
                for kde in [false, true] {
                    assert_eq!(plasma_refresh_allowed(sway, managed, kde),
                        (sway, managed, kde) == (false, false, true));
                }
            }
        }
        let read = |raw: &str| parse_kscreen_doctor_outputs_refresh(raw, "DSI-1");
        let panel = "Output: 1 DSI-1\nenabled\nconnected\nModes: 0:1080x1920@119.880! 1:1080x1920@59.940*!\n";
        let tv = "Output: 2 DP-1 DSI-1\nenabled\nModes: 0:1920x1080@120*\n";
        assert_eq!(read(&format!("{tv}{panel}")), Some(OdinRefreshRate::Hz60));
        assert_eq!(read(&format!("{panel}{tv}")), Some(OdinRefreshRate::Hz60));
        assert_eq!(read(tv), None);
        for invalid in [
            panel.replace("enabled", "disabled"), panel.replace("connected", "disconnected"),
            panel.replace("enabled", ""), panel.replace("Modes:", "Model:"),
            panel.replace("119.880!", "119.880*"), panel.replace("59.940*!", "59.940garbage*"),
            panel.replace("59.940*!", "59.940!"), panel.replace("1080x1920", "1920x1080"),
            format!("{panel}Output: 3 DSI-1\ndisabled\n"),
        ] {
            assert_eq!(read(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn w52_m28k_fractional_telemetry_is_not_a_noop_or_rollback_receipt() {
        use serde_json::json;
        use std::cell::Cell;
        use OdinRefreshRate::{Hz60, Hz120};
        let mode = |refresh: u32| json!({"width":1080,"height":1920,"refresh":refresh});
        let panel = |id: u32, mhz: u32| json!({"name":"DSI-1","id":id,"active":true,
            "power":true,"transform":"normal","current_mode":mode(mhz),
            "modes":[mode(59_940),mode(119_880)]});
        let input = |row: Value| json!([row]);
        let mut no_identity = panel(1, 59_940);
        no_identity["id"] = json!(0);
        let mut ambiguous = panel(1, 59_940);
        ambiguous["modes"] = json!([mode(59_940),mode(60_000),mode(119_880)]);
        for row in [no_identity, ambiguous] {
            let outputs = input(row);
            assert_eq!(observed_native_panel_mhz(&outputs), Some(59_940));
            let fence = SwayRefreshFence::default();
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("panel_refresh.json");
            let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || Some(Hz120));
            let result = store.apply_and_persist_with(PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(Hz60), true, |_| panic!("unexpected setter"),
                || fence.accept(SwayPanelReadback::from_outputs(&outputs))?.transaction_rate());
            assert!(result.is_err());
            assert_eq!(store.baseline(), Hz120);
            assert!(!path.exists());
        }

        // Lost head after a positive SET: a replacement with the selected
        // nominal rate cannot receipt success or receive the old rollback.
        let fence = SwayRefreshFence::default();
        let replaced = Cell::new(false);
        let writes = Cell::new(0);
        let sample = || {
            let row = if replaced.get() { panel(42, 59_940) } else { panel(7, 119_880) };
            fence.accept(SwayPanelReadback::from_outputs(&input(row)))
        };
        let result = reconcile_refresh_target(Hz60, |next| {
            let target = sample().and_then(|obs| obs.refresh_target(next)).ok_or("retired head")?;
            assert_eq!(target.mhz, 59_940);
            writes.set(writes.get() + 1);
            replaced.set(true);
            Ok(())
        }, || sample()?.transaction_rate(), || true);
        assert!(result.is_err());
        assert_eq!(writes.get(), 1);
        replaced.set(false);
        assert!(sample().is_none());
        let fresh = SwayRefreshFence::default();
        let current = fresh.accept(SwayPanelReadback::from_outputs(&input(panel(42, 59_940)))).unwrap();
        assert_eq!(current.transaction_rate(), Some(Hz60));
        assert_eq!(current.refresh_target(Hz120).unwrap().mhz, 119_880);
    }

    #[test]
    fn kscreen_doctor_argv_validation_and_output_parsing() {
        assert_eq!(
            build_kscreen_doctor_mode_arg("DSI-1", 1080, 1920, 60),
            Ok("output.DSI-1.mode.1080x1920@60".to_owned())
        );
        assert_eq!(
            KScreenDoctorRefreshApplier::odin3().mode_arg_for(OdinRefreshRate::Hz120),
            Ok("output.DSI-1.mode.1080x1920@120".to_owned())
        );
        assert!(build_kscreen_doctor_mode_arg("", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("-DSI-1", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1; rm -rf /", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1", 0, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1", 1080, 1920, 481).is_err());

        let kscreen_out = "\x1b[01;32mOutput: \x1b[0;0m1 DSI-1\n\
            \tenabled\n\
            \tModes:  1:1080x1920@120!  2:1080x1920@60* \n";
        assert_eq!(
            parse_kscreen_doctor_outputs_refresh(kscreen_out, "DSI-1"),
            Some(OdinRefreshRate::Hz60)
        );

        let sway_out = r#"[{"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":120000}}]"#;
        assert_eq!(
            parse_sway_get_outputs_refresh(sway_out, "DSI-1"),
            Some(OdinRefreshRate::Hz120)
        );
    }

    #[test]
    fn panel_refresh_store_persists_baseline_and_restores_after_per_game_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");

        // Absent file initializes from live probe (60Hz).
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || {
            Some(OdinRefreshRate::Hz60)
        });
        assert_eq!(store.baseline(), OdinRefreshRate::Hz60);

        // Switching baseline to 120Hz persists atomically across reload.
        store
            .set_baseline(OdinRefreshRate::Hz120)
            .expect("persist baseline");
        store
            .set_game_override(70300, OdinRefreshRate::Hz60)
            .expect("persist per-game override");
        assert_eq!(store.game_override(70300), Some(OdinRefreshRate::Hz60));

        let mut reloaded = PanelRefreshStore::load_or_init_from_path(path, || {
            panic!("live probe should not run when persisted config exists")
        });
        assert_eq!(reloaded.baseline(), OdinRefreshRate::Hz120);
        assert_eq!(reloaded.effective_rate(None), OdinRefreshRate::Hz120);
        assert_eq!(reloaded.effective_rate(Some(70300)), OdinRefreshRate::Hz60);

        // Entering overridden game switches to 60Hz; exiting restores baseline 120Hz.
        assert_eq!(
            reloaded.observe_active_game(Some(70300)),
            Some(OdinRefreshRate::Hz60)
        );
        assert_eq!(reloaded.observe_active_game(Some(70300)), None);
        assert_eq!(
            reloaded.observe_active_game(None),
            Some(OdinRefreshRate::Hz120)
        );

        reloaded
            .clear_game_override(70300)
            .expect("clear per-game override");
        assert_eq!(reloaded.effective_rate(Some(70300)), OdinRefreshRate::Hz120);
    }

    #[test]
    fn user_set_baseline_wins_over_late_background_probe() {
        use std::sync::{Arc, mpsc};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");

        // Unmodified first-boot store defaults immediately to 120Hz and accepts
        // a detached probe result before any explicit user change.
        let mut fresh = PanelRefreshStore::load_or_init_from_path(path.clone(), || None);
        assert_eq!(fresh.baseline(), ODIN3_LAUNCHER_BASELINE_RATE);
        assert!(fresh.apply_probed_baseline(OdinRefreshRate::Hz60));
        assert_eq!(fresh.baseline(), OdinRefreshRate::Hz60);

        // Simulate a late-arriving detached `aurora-refresh-probe` thread racing
        // against an explicit `set_baseline()` call: the user's choice must win.
        let race_path = dir.path().join("panel_refresh_race.json");
        let shared = Arc::new(Mutex::new(PanelRefreshStore::load_or_init_from_path(
            race_path.clone(),
            || None,
        )));
        let (tx, rx) = mpsc::channel::<()>();
        let worker_store = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("aurora-refresh-probe-test".to_owned())
            .spawn(move || {
                rx.recv().expect("release probe");
                let mut guard = worker_store.lock().unwrap_or_else(|e| e.into_inner());
                guard.apply_probed_baseline(OdinRefreshRate::Hz60)
            })
            .expect("spawn probe test thread");

        shared
            .lock()
            .unwrap()
            .set_baseline(OdinRefreshRate::Hz120)
            .expect("persist explicit user baseline");
        tx.send(()).expect("signal probe");

        let applied = worker.join().expect("join probe test thread");
        assert!(!applied, "late probe must not overwrite user-modified baseline");
        assert_eq!(shared.lock().unwrap().baseline(), OdinRefreshRate::Hz120);

        // A store reloaded from an existing persisted config also ignores late probes.
        let mut reloaded = PanelRefreshStore::load_or_init_from_path(race_path, || {
            panic!("live probe must not run when persisted config exists")
        });
        assert!(!reloaded.apply_probed_baseline(OdinRefreshRate::Hz60));
        assert_eq!(reloaded.baseline(), OdinRefreshRate::Hz120);
    }
}

#[cfg(test)]
mod w21_refresh_tests {
    use super::*;
    #[test]
    fn switching_to_an_unconfigured_game_restores_baseline_before_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PanelRefreshStore::load_or_init_from_path(
            dir.path().join("panel_refresh.json"), || Some(OdinRefreshRate::Hz120),
        );
        store.set_game_override(24, OdinRefreshRate::Hz60).unwrap();
        assert_eq!(store.observe_active_game(Some(24)), Some(OdinRefreshRate::Hz60));
        assert_eq!(store.observe_active_game(Some(25)), Some(OdinRefreshRate::Hz120));
        assert_eq!(store.observe_active_game(None), Some(OdinRefreshRate::Hz120));
        assert_eq!(store.observe_active_game(None), None);
        assert_eq!(store.current_target_rate(), OdinRefreshRate::Hz120);
        // Do not synthesize custom modes missing from the calibrated panel contract.
        assert_eq!(OdinRefreshRate::from_hz(90), None);
    }

    #[test]
    fn w52_panel_refresh_command_deadline_and_output_bounds_use_owned_retirement() {
        use std::cell::Cell;
        let ticks = Cell::new(0);
        let polls = Cell::new(0);
        let retired = Cell::new(0);
        let pending = await_refresh_command::<()>(|| {
            polls.set(polls.get() + 1);
            Ok(None) // unanswered operation, no external command
        }, || ticks.get() == 3, || ticks.set(ticks.get() + 1));
        assert_eq!(finish_refresh_command(pending, || retired.set(retired.get() + 1)),
            Err(REFRESH_COMMAND_TIMEOUT_ERROR));
        assert_eq!(polls.get(), 3);
        assert_eq!(retired.get(), 1);
        // A reply becoming available on the deadline is not success either.
        ticks.set(0);
        let late = await_refresh_command(|| { ticks.set(3); Ok(Some("late positive")) },
            || ticks.get() >= 3, || panic!("already returned a result"));
        assert_eq!(finish_refresh_command(late, || retired.set(retired.get() + 1)),
            Err(REFRESH_COMMAND_TIMEOUT_ERROR));
        assert_eq!(retired.get(), 2);
        ticks.set(0);
        let ready = await_refresh_command(|| Ok(Some("actual timely receipt")),
            || ticks.get() >= 3, || panic!("already ready"));
        assert_eq!(finish_refresh_command(ready, || panic!("do not terminate a reaped success")),
            Ok("actual timely receipt"));

        let mut bytes = Vec::new();
        let mut complete = std::io::Cursor::new(b"verified".as_slice());
        assert!(drain_refresh_pipe(&mut complete, &mut bytes, 8).unwrap());
        assert_eq!(bytes, b"verified");
        let mut over = std::io::Cursor::new(b"x".as_slice());
        assert_eq!(drain_refresh_pipe(&mut over, &mut bytes, 8),
            Err("panel refresh command output exceeds limit"));
        assert_eq!(bytes, b"verified", "do not accept a truncated positive receipt");
        struct Unanswered { calls: usize, kind: std::io::ErrorKind }
        impl Read for Unanswered {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                self.calls += 1;
                Err(self.kind.into())
            }
        }
        for (kind, expected_calls) in [
            (std::io::ErrorKind::WouldBlock, 1), (std::io::ErrorKind::Interrupted, 16),
        ] {
            let mut pipe = Unanswered { calls: 0, kind };
            assert!(!drain_refresh_pipe(&mut pipe, &mut bytes, 8).unwrap());
            assert_eq!(pipe.calls, expected_calls, "bounded read burst before clock recheck");
        }
    }

    #[test]
    fn w52_panel_refresh_latest_context_coalesces_unanswered_a_b_exit() {
        use std::cell::{Cell, RefCell};
        let a = ActiveRefreshRequest { app: Some(24), generation: 1 };
        let b = ActiveRefreshRequest { app: Some(25), generation: 2 };
        let exit = ActiveRefreshRequest { app: None, generation: 3 };
        let queue = Mutex::new(ActiveRefreshQueue::default());
        let current = Cell::new(a);
        let live = Cell::new(OdinRefreshRate::Hz60);
        let seen = RefCell::new(Vec::new());
        let writes = RefCell::new(Vec::new());
        let receipts = RefCell::new(Vec::new());
        {
            let mut q = queue.lock().unwrap();
            q.submit(a);
            assert!(q.reserve_worker());
            assert!(!q.reserve_worker(), "only one worker while waiting on writer/command");
        }
        // Simulate the real drain loop on a synthetic timeout clock. A's read
        // never responds; B and then exit replace the pending target during it.
        drain_active_refresh_queue(&queue, |request| {
            seen.borrow_mut().push(request);
            let target = if request.app.is_some() { OdinRefreshRate::Hz60 } else { OdinRefreshRate::Hz120 };
            let result = reconcile_refresh_target(target, |rate| {
                writes.borrow_mut().push((request, rate));
                live.set(rate);
                Ok(())
            }, || {
                if request == a {
                    let ticks = Cell::new(0);
                    let result = await_refresh_command::<OdinRefreshRate>(|| Ok(None),
                        || ticks.get() >= 3, || {
                            ticks.set(ticks.get() + 1);
                            if ticks.get() <= 2 {
                                let next = if ticks.get() == 1 { b } else { exit };
                                current.set(next);
                                let mut q = queue.lock().unwrap();
                                q.submit(next);
                                assert!(!q.reserve_worker(), "no new thread for another context");
                            }
                        });
                    assert_eq!(result, Err(REFRESH_COMMAND_TIMEOUT_ERROR));
                    result.ok()
                } else {
                    Some(live.get())
                }
            }, || current.get() == request);
            receipts.borrow_mut().push(result);
        });
        assert_eq!(*seen.borrow(), [a, exit], "intermediate B never owns the writer");
        assert_eq!(*writes.borrow(), [(exit, OdinRefreshRate::Hz120)]);
        assert_eq!(*receipts.borrow(), [
            Err(PanelRefreshError::ApplyFailed("refresh context superseded")), Ok(OdinRefreshRate::Hz120)
        ]);
        assert_eq!(live.get(), OdinRefreshRate::Hz120);
        let mut q = queue.lock().unwrap();
        assert!(!q.running && q.latest.is_none());
        // Thread spawn failure keeps the newest work and releases reservation.
        q.submit(a);
        assert!(q.reserve_worker());
        q.spawn_failed();
        q.submit(exit);
        assert!(q.reserve_worker());
        assert_eq!(q.next(), Some(exit));
        assert_eq!(q.next(), None);
        assert!(!q.running);
        drop(q);

        // Outcome-preserving drain retains only the latest failed context and
        // binds it to at most one attempt per verifiable DSI-1 return ticket.
        let outcome_queue = Mutex::new(ActiveRefreshQueue::default());
        {
            let mut oq = outcome_queue.lock().unwrap();
            oq.submit(a);
            assert!(oq.reserve_worker());
        }
        drain_active_refresh_queue_with_outcomes(&outcome_queue, |req| {
            if req == a {
                let mut oq = outcome_queue.lock().unwrap();
                oq.submit(b);
                oq.submit(exit);
                RefreshAttemptOutcome::Superseded
            } else {
                RefreshAttemptOutcome::Failed {
                    target: OdinRefreshRate::Hz120,
                    observed_scope: None,
                    panel_absent: true,
                }
            }
        });
        let mut oq = outcome_queue.lock().unwrap();
        assert_eq!(
            oq.pending_resume,
            Some(PendingPanelResume {
                app: None,
                target: OdinRefreshRate::Hz120,
                generation: exit.generation,
                attempted_ticket: None,
            })
        );
        // Supply a real return rather than manufacturing a ticket.
        assert_eq!(oq.observe_panel_scope(SwayPanelReadback::verifiable_scope(&return_outputs(8))), Some(1));
        // Stale A/B contexts cannot claim exit's pending resume.
        assert!(oq.queue_resume_for_ticket(Some(24), OdinRefreshRate::Hz60, 1, || 4).is_none());
        assert!(oq.queue_resume_for_ticket(Some(25), OdinRefreshRate::Hz60, 1, || 4).is_none());
        let resumed = oq.queue_resume_for_ticket(None, OdinRefreshRate::Hz120, 1, || 4).unwrap();
        assert_eq!(resumed, ActiveRefreshRequest { app: None, generation: 4 });
        // Same ticket cannot queue a second time while pending or after consumption.
        assert!(oq.queue_resume_for_ticket(None, OdinRefreshRate::Hz120, 1, || 5).is_none());
    }

    fn return_outputs(id: u64) -> Value {
        let mode = |refresh| serde_json::json!({"width":1080, "height":1920, "refresh":refresh});
        serde_json::json!([{"id":id, "name":"DSI-1", "active":true, "power":true,
            "non_desktop":false, "transform":"90", "current_mode":mode(120_088),
            "modes":[mode(60_090),mode(120_088)]}])
    }

    #[test]
    fn w53_dock_readback_late_return_cannot_rebind_or_retire_the_new_epoch() {
        use OdinRefreshRate::Hz60;
        let mut queue = ActiveRefreshQueue::default();
        let start = ActiveRefreshRequest { app: Some(42), generation: 1 };
        let a = return_outputs(7);
        let b = return_outputs(8);
        let mut external = a.clone();
        external[0]["name"] = "DP-1".into();
        let failed = || RefreshAttemptOutcome::Failed {target:Hz60, observed_scope:None, panel_absent:true};
        queue.submit(start);
        assert!(queue.reserve_worker());
        assert_eq!(queue.next(), Some(start));
        queue.finish_attempt(start, failed());
        assert_eq!(queue.next(), None);
        assert_eq!(queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&external)), None);
        let first = queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&a)).unwrap();
        let resume = queue.queue_resume_for_ticket(Some(42), Hz60, first, || 2).unwrap();
        assert!(queue.reserve_worker());
        assert_eq!(queue.next(), Some(resume));
        let (ticket, scope) = queue.return_witness(resume).unwrap().unwrap();
        assert_eq!(ticket, first);

        // The worker has not probed yet. A new DSI (same exact timings)
        // already replaced the reviewed one, even before another UI poll.
        let fence = SwayRefreshFence::default();
        fence.first.set(Some(scope)).unwrap();
        let attempts = std::cell::Cell::new(0);
        assert!(reconcile_refresh_target(Hz60, |_| {
            attempts.set(attempts.get() + 1); Ok(())
        }, || fence.accept(SwayPanelReadback::from_outputs(&b))?.transaction_rate(),
           || queue.current_panel_ticket(ticket)).is_err());
        assert_eq!(attempts.get(), 0);
        assert!(fence.accept(SwayPanelReadback::from_outputs(&a)).is_none());

        assert_eq!(queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&external)), None);
        assert!(queue.return_witness(resume).is_err());
        // The same original monitor reappears after detach: equality of scope
        // is not continuity of the old ticket. Its late result cannot clear
        // the pending target, poison the new epoch, or issue another write.
        let second = queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&a)).unwrap();
        assert_ne!(first, second);
        queue.finish_attempt(resume, RefreshAttemptOutcome::Applied(Hz60));
        assert!(queue.pending_resume.is_some());
        assert_eq!(queue.next(), None);
        assert!(queue.queue_resume_for_ticket(Some(42), Hz60, first, || panic!("stale ticket")).is_none());
        let fresh = queue.queue_resume_for_ticket(Some(42), Hz60, second, || 3).unwrap();
        assert!(queue.reserve_worker());
        assert_eq!(queue.next(), Some(fresh));
        queue.finish_attempt(resume, failed());
        assert_eq!(queue.return_witness(fresh).unwrap().unwrap().0, second);
        queue.finish_attempt(fresh, failed());
        assert_eq!(queue.next(), None);
        let same = queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&a)).unwrap();
        assert_eq!(same, second);
        assert!(queue.queue_resume_for_ticket(Some(42), Hz60, same, || panic!("retry loop")).is_none());
    }


    #[test]
    fn m54m_regular_refresh_failure_keeps_new_internal_panel_review() {
        use OdinRefreshRate::{Hz60, Hz120};

        let original = return_outputs(7);
        let returned = return_outputs(8);
        let mut external_only = original.clone();
        external_only[0]["name"] = "DP-1".into();
        for old_probe in [&original, &external_only] {
            let mut queue = ActiveRefreshQueue::default();
            let first = queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&original)).unwrap();
            let start = ActiveRefreshRequest { app: Some(42), generation: 1 };
            queue.submit(start);
            assert!(queue.reserve_worker());
            assert_eq!(queue.next(), Some(start));
            assert_eq!(queue.return_witness(start), Ok(None), "ordinary automatic transition");
            assert_eq!(queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&external_only)), None);
            let current = SwayPanelReadback::from_outputs(&returned).unwrap();
            assert_eq!(current.transaction_rate(), Some(Hz120));
            let ticket = queue.observe_panel_scope(current.scope.clone()).unwrap();
            assert_ne!(ticket, first);
            let review = SettingsPanelTicket::fixture(&returned, ticket, 1).unwrap();
            assert!(review.allows(Hz60), "fresh internal manual choice");
            let old_scope = SwayPanelReadback::verifiable_scope(old_probe);
            queue.finish_attempt(start, RefreshAttemptOutcome::Failed {
                target: Hz60, panel_absent: old_scope.is_none(), observed_scope: old_scope,
            });

            assert!(queue.current_panel_ticket(ticket), "late failure retired a newer manual review");
            assert_eq!(queue.panel_scope.as_ref(), Some(&review.scope));
            assert_eq!(queue.next(), None);
            assert!(queue.queue_resume_for_ticket(None, Hz120, ticket, || panic!("wrong context")).is_none());
            assert!(queue.queue_resume_for_ticket(Some(42), Hz60, first, || panic!("old ticket")).is_none());
            let resume = queue.queue_resume_for_ticket(Some(42), Hz60, ticket, || 2).unwrap();
            assert!(queue.reserve_worker());
            assert_eq!(queue.next(), Some(resume));
            assert_eq!(queue.return_witness(resume).unwrap().unwrap().0, ticket);
            queue.finish_attempt(resume, RefreshAttemptOutcome::Applied(Hz60));
            assert_eq!(queue.next(), None);
            assert!(queue.queue_resume_for_ticket(Some(42), Hz60, ticket, || panic!("already resolved")).is_none());
        }
    }

    #[test]
    fn m54m_regular_refresh_cannot_resurrect_departed_panel_from_old_failure() {
        use OdinRefreshRate::Hz60;

        let internal = return_outputs(7);
        let mut external_only = internal.clone();
        external_only[0]["name"] = "DP-1".into();
        let scope = SwayPanelReadback::verifiable_scope(&internal);
        let mut queue = ActiveRefreshQueue::default();
        let retired = queue.observe_panel_scope(scope.clone()).unwrap();
        let start = ActiveRefreshRequest { app: None, generation: 1 };
        queue.submit(start);
        assert!(queue.reserve_worker());
        assert_eq!(queue.next(), Some(start));
        assert_eq!(queue.observe_panel_scope(SwayPanelReadback::verifiable_scope(&external_only)), None);
        queue.finish_attempt(start, RefreshAttemptOutcome::Failed {
            target: Hz60, observed_scope: scope.clone(), panel_absent: false,
        });
        assert!(queue.panel_scope.is_none(), "old worker created new internal evidence after undock topology loss");
        assert_eq!(queue.panel_ticket, retired, "worker must not mint a return ticket");
        assert_eq!(queue.next(), None);
        assert!(queue.queue_resume_for_ticket(None, Hz60, retired, || panic!("retired panel")).is_none());

        let fresh = queue.observe_panel_scope(scope).unwrap();
        assert_ne!(fresh, retired);
        assert!(queue.queue_resume_for_ticket(None, Hz60, fresh, || 2).is_some());
    }

    #[test]
    fn w53_panel_refresh_undock_resume_sequences_and_stale_guard() {
        use serde_json::json;
        use std::cell::{Cell, RefCell};
        use OdinRefreshRate::{Hz60, Hz120};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || Some(Hz120));
        store.set_baseline(Hz120).unwrap();
        store.set_game_override(42, Hz60).unwrap();
        let saved_before = read_config_from_path(&path).unwrap();

        let mode = |refresh: u32| json!({"width": 1080, "height": 1920, "refresh": refresh});
        let dsi_outputs = |id: u64, refresh: u32| {
            json!([{
                "id": id,
                "name": "DSI-1",
                "active": true,
                "power": true,
                "non_desktop": false,
                "transform": "90",
                "current_mode": mode(refresh),
                "modes": [mode(60_090), mode(120_088)]
            }])
        };
        let external_only = json!([{
            "id": 99,
            "name": "DP-1",
            "active": true,
            "power": true,
            "non_desktop": false,
            "transform": "normal",
            "current_mode": {"width": 3840, "height": 2160, "refresh": 59_940},
            "modes": [{"width": 3840, "height": 2160, "refresh": 59_940}]
        }]);

        let queue = Mutex::new(ActiveRefreshQueue::default());
        let gen_seq = Cell::new(0u64);
        let next_gen = || {
            let g = gen_seq.get() + 1;
            gen_seq.set(g);
            g
        };
        let live_outputs = RefCell::new(external_only.clone());
        let active_app = Cell::new(None::<u32>);
        let reject_apply = Cell::new(false);
        let lease_held = Cell::new(false);
        let writes: RefCell<Vec<(Option<u32>, String)>> = RefCell::new(Vec::new());

        let run_worker = |store_ref: &PanelRefreshStore| {
            let should_run = queue.lock().unwrap().reserve_worker();
            if !should_run { return; }
            drain_active_refresh_queue_with_outcomes(&queue, |req| {
                let target = store_ref.effective_rate(req.app);
                let still_current = || {
                    req.generation == gen_seq.get()
                        && active_app.get() == req.app
                        && store_ref.last_active_app == req.app
                        && store_ref.effective_rate(req.app) == target
                };
                if !still_current() {
                    return RefreshAttemptOutcome::Superseded;
                }
                if lease_held.get() {
                    return RefreshAttemptOutcome::Failed {
                        target,
                        observed_scope: None,
                        panel_absent: false,
                    };
                }
                let fence = SwayRefreshFence::default();
                let sample = || fence.accept(SwayPanelReadback::from_outputs(&live_outputs.borrow()));
                let result = reconcile_refresh_target(
                    target,
                    |next_rate| {
                        let live = sample().ok_or("panel compositor/mode identity changed")?;
                        let timing = live.refresh_target(next_rate)
                            .ok_or("exact same-geometry panel timing unavailable")?;
                        let cmd = timing.command();
                        assert!(cmd.starts_with("output DSI-1 mode "));
                        assert!(!cmd.contains("DP-1") && !cmd.contains("dpms") && !cmd.contains("power"));
                        writes.borrow_mut().push((req.app, cmd));
                        if reject_apply.get() {
                            return Err("synthetic compositor rejection");
                        }
                        let id = live.scope.as_ref().map_or(10, |s| s.id);
                        *live_outputs.borrow_mut() = dsi_outputs(id, timing.mhz);
                        Ok(())
                    },
                    || sample()?.transaction_rate(),
                    still_current,
                );
                match result {
                    Ok(applied) => RefreshAttemptOutcome::Applied(applied),
                    Err(_) if !still_current() => RefreshAttemptOutcome::Superseded,
                    Err(_) => {
                        let observed_scope = if fence.retired.get() {
                            None
                        } else {
                            fence.first.get().and_then(|scope| scope.clone())
                        };
                        let panel_absent = observed_scope.is_none();
                        RefreshAttemptOutcome::Failed { target, observed_scope, panel_absent }
                    }
                }
            });
        };

        let observe_outputs = |store_ref: &PanelRefreshStore, outputs: &Value| {
            let scope = SwayPanelReadback::verifiable_scope(outputs);
            let mut q = queue.lock().unwrap();
            let ticket = q.observe_panel_scope(scope);
            if let Some(ticket) = ticket
                && store_ref.last_active_app == active_app.get()
            {
                let expected = store_ref.effective_rate(active_app.get());
                let _ = q.queue_resume_for_ticket(active_app.get(), expected, ticket, &next_gen);
            }
            drop(q);
            run_worker(store_ref);
        };

        // Sequence 1: Game A (60 Hz override) starts while external-only (no DSI-1) ->
        // fails with zero writes -> same A, healthy DSI-1 returns at 120.088 Hz ->
        // resumes ONCE and switches to 60.090 Hz without touching DP-1/DPMS/disk.
        active_app.set(Some(42));
        let expected_a = store.observe_active_game(Some(42)).expect("A transition");
        assert_eq!(expected_a, Hz60);
        queue.lock().unwrap().submit(ActiveRefreshRequest { app: Some(42), generation: next_gen() });
        run_worker(&store);
        assert!(writes.borrow().is_empty(), "external-only must issue zero writes");
        assert!(queue.lock().unwrap().pending_resume.is_some());
        // Repeated same-app frames while still external-only do nothing.
        assert_eq!(store.observe_active_game(Some(42)), None);
        observe_outputs(&store, &external_only);
        assert!(writes.borrow().is_empty());

        // Unplug external: healthy DSI-1 returns at old 120.088 Hz.
        *live_outputs.borrow_mut() = dsi_outputs(10, 120_088);
        observe_outputs(&store, &dsi_outputs(10, 120_088));
        assert_eq!(
            *writes.borrow(),
            [(Some(42), "output DSI-1 mode 1080x1920@60.090Hz".to_owned())]
        );
        assert_eq!(observed_native_panel_mhz(&live_outputs.borrow()), Some(60_090));
        assert!(queue.lock().unwrap().pending_resume.is_none());

        // Sequence 3a: Repeated observation of the same DSI-1 ticket issues zero extra writes.
        for _ in 0..4 {
            observe_outputs(&store, &dsi_outputs(10, 60_090));
        }
        assert_eq!(writes.borrow().len(), 1);

        // Sequence 2: Game A exits while external-only (no DSI-1) -> baseline 120 Hz
        // fails with zero writes -> idle DSI-1 returns still at old 60.090 Hz ->
        // resumes ONCE and restores 120.088 Hz baseline.
        *live_outputs.borrow_mut() = external_only.clone();
        observe_outputs(&store, &external_only);
        active_app.set(None);
        let expected_idle = store.observe_active_game(None).expect("exit transition");
        assert_eq!(expected_idle, Hz120);
        queue.lock().unwrap().submit(ActiveRefreshRequest { app: None, generation: next_gen() });
        run_worker(&store);
        assert_eq!(writes.borrow().len(), 1);

        // Resolution lease held during first return blocks write, then cleared on next return.
        *live_outputs.borrow_mut() = dsi_outputs(11, 60_090);
        lease_held.set(true);
        observe_outputs(&store, &dsi_outputs(11, 60_090));
        assert_eq!(writes.borrow().len(), 1, "resolution lease must block panel write");
        lease_held.set(false);
        // Same ticket 11 was already attempted during lease hold; observing same ticket does not loop.
        observe_outputs(&store, &dsi_outputs(11, 60_090));
        assert_eq!(writes.borrow().len(), 1);
        // A genuine new verifiable DSI-1 return epoch (id 12) resumes once and restores 120.088 Hz.
        *live_outputs.borrow_mut() = dsi_outputs(12, 60_090);
        observe_outputs(&store, &dsi_outputs(12, 60_090));
        assert_eq!(
            *writes.borrow(),
            [
                (Some(42), "output DSI-1 mode 1080x1920@60.090Hz".to_owned()),
                (None, "output DSI-1 mode 1080x1920@120.088Hz".to_owned()),
            ]
        );
        assert_eq!(observed_native_panel_mhz(&live_outputs.borrow()), Some(120_088));

        // Sequence 3b: Apply failure while DSI-1 is present binds attempted_ticket
        // to that scope so repeated polls of the same ticket NEVER retry-loop.
        *live_outputs.borrow_mut() = external_only.clone();
        observe_outputs(&store, &external_only);
        active_app.set(Some(42));
        assert_eq!(store.observe_active_game(Some(42)), Some(Hz60));
        queue.lock().unwrap().submit(ActiveRefreshRequest { app: Some(42), generation: next_gen() });
        run_worker(&store);
        assert_eq!(writes.borrow().len(), 2);

        reject_apply.set(true);
        *live_outputs.borrow_mut() = dsi_outputs(13, 120_088);
        observe_outputs(&store, &dsi_outputs(13, 120_088));
        assert_eq!(writes.borrow().len(), 3, "exactly one attempt on return ticket");
        for _ in 0..5 {
            observe_outputs(&store, &dsi_outputs(13, 120_088));
        }
        assert_eq!(writes.borrow().len(), 3, "same ticket must never loop-retry after failure");
        reject_apply.set(false);

        // Sequence 4: During wait, A -> B (B uses 120 Hz baseline) and stale recovery for A arrives.
        // A must get ZERO writes; only B's target runs on a fresh DSI-1 return.
        *live_outputs.borrow_mut() = external_only.clone();
        observe_outputs(&store, &external_only);
        writes.borrow_mut().clear();
        active_app.set(Some(42));
        let _ = store.observe_active_game(None);
        let _ = store.observe_active_game(Some(42));
        queue.lock().unwrap().submit(ActiveRefreshRequest { app: Some(42), generation: next_gen() });
        run_worker(&store);
        assert!(writes.borrow().is_empty());

        // Switch A -> B (unconfigured game 99 -> baseline 120 Hz) before DSI-1 returns.
        active_app.set(Some(99));
        assert_eq!(store.observe_active_game(Some(99)), Some(Hz120));
        queue.lock().unwrap().submit(ActiveRefreshRequest { app: Some(99), generation: next_gen() });
        run_worker(&store);
        assert!(writes.borrow().is_empty());

        // Stale recovery for A with any ticket is refused; zero writes for A.
        let stale_ticket = queue
            .lock()
            .unwrap()
            .observe_panel_scope(SwayPanelReadback::verifiable_scope(&dsi_outputs(14, 60_090)))
            .unwrap();
        assert!(
            queue
                .lock()
                .unwrap()
                .queue_resume_for_ticket(Some(42), Hz60, stale_ticket, &next_gen)
                .is_none(),
            "stale recovery for A after A->B must be refused"
        );
        assert!(writes.borrow().is_empty());

        // Now B's genuine DSI-1 return (at old 60.090 Hz) reconciles B's 120 Hz target ONCE.
        *live_outputs.borrow_mut() = dsi_outputs(14, 60_090);
        {
            let mut q = queue.lock().unwrap();
            let req = q
                .queue_resume_for_ticket(Some(99), Hz120, stale_ticket, &next_gen)
                .expect("B resumes once on fresh return ticket");
            assert_eq!(req.app, Some(99));
        }
        run_worker(&store);
        assert_eq!(
            *writes.borrow(),
            [(Some(99), "output DSI-1 mode 1080x1920@120.088Hz".to_owned())]
        );
        assert!(writes.borrow().iter().all(|(app, _)| *app != Some(42)));
        assert_eq!(read_config_from_path(&path).unwrap(), saved_before, "undock resume never rewrites panel_refresh.json");
    }

    #[test]
    fn w52_panel_refresh_timeout_even_if_mode_changed_never_success_and_latest_restores() {
        use std::cell::Cell;
        let old = OdinRefreshRate::Hz120;
        let target = OdinRefreshRate::Hz60;
        let live = Cell::new(old);
        let mut writes = Vec::new();
        let result = reconcile_refresh_target(target, |rate| {
            writes.push(rate);
            live.set(rate);
            if rate == target { Err(REFRESH_COMMAND_TIMEOUT_ERROR) } else { Ok(()) }
        }, || Some(live.get()), || true);
        assert_eq!(result, Err(PanelRefreshError::ApplyFailed(REFRESH_COMMAND_TIMEOUT_ERROR)));
        assert_eq!(writes, [target, old], "a timely current rollback is still readback verified");
        assert_eq!(live.get(), old);

        let current = Cell::new(true);
        writes.clear();
        let result = reconcile_refresh_target(target, |rate| {
            writes.push(rate);
            live.set(rate); // possible late real change after lost acknowledgement
            current.set(false);
            Err("refresh context superseded")
        }, || Some(live.get()), || current.get());
        assert_eq!(result, Err(PanelRefreshError::ApplyFailed("refresh context superseded")));
        assert_eq!(writes, [target], "retired worker cannot issue rollback setter");
        assert_eq!(live.get(), target);
        // The next context must probe the actual changed mode, not assume the
        // old job failed harmlessly, and restore exactly its own baseline.
        current.set(true);
        assert_eq!(reconcile_refresh_target(old, |rate| {
            writes.push(rate); live.set(rate); Ok(())
        }, || Some(live.get()), || current.get()), Ok(old));
        assert_eq!(writes, [target, old]);
        assert_eq!(live.get(), old);
    }

    #[test]
    fn require_one_positive_sway_receipt() {
        assert!(sway_mode_accepted(br#"[{"success":true}]"#));
        for raw in [b"".as_slice(), b"[]", br#"[{"success":false}]"#, br#"[{"success":true},{}]"#] {
            assert!(!sway_mode_accepted(raw));
        }
        assert_eq!(OdinRefreshRate::from_mhz(u32::MAX), None);
    }
}

#[cfg(test)]
mod w94_p02b05_refresh_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn w94_p02b05_60hz_120hz_auto_apply_verify_and_roundtrip_panel_refresh_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || None);
        assert_eq!(store.baseline(), ODIN3_LAUNCHER_BASELINE_RATE);
        assert!(!path.exists());

        let live = Cell::new(Some(OdinRefreshRate::Hz120));
        let mut applied_cmds: Vec<String> = Vec::new();
        let applier = SwayRefreshApplier::odin3();

        // 1. Global Auto -> 60 Hz: switches DSI-1 to 60 Hz, confirms live readback, writes & reads back panel_refresh.json.
        let r60 = store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |rate| {
                    applied_cmds.push(applier.command_for(rate)?);
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("60 Hz apply and persist must succeed");
        assert_eq!(
            r60,
            PanelRefreshReceipt {
                target: OdinRefreshRate::Hz60,
                observed_live: Some(OdinRefreshRate::Hz60),
                persisted: true,
            }
        );
        assert_eq!(applied_cmds, vec!["output DSI-1 mode 1080x1920@60Hz"]);
        assert_eq!(store.baseline(), OdinRefreshRate::Hz60);
        let on_disk = read_config_from_path(&path).expect("read back panel_refresh.json");
        assert_eq!(on_disk.baseline, OdinRefreshRate::Hz60);
        assert!(on_disk.per_game.is_empty());
        // Atomic rename leaves zero temporary files behind.
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["panel_refresh.json".to_owned()]);
        // Late startup probe must never overwrite explicit 60 Hz persistence.
        assert!(!store.apply_probed_baseline(OdinRefreshRate::Hz120));

        // 2. Global 60 Hz -> 120 Hz: switches DSI-1 back to 120 Hz and updates panel_refresh.json.
        let r120 = store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz120),
                true,
                |rate| {
                    applied_cmds.push(applier.command_for(rate)?);
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("120 Hz apply and persist must succeed");
        assert_eq!(r120.target, OdinRefreshRate::Hz120);
        assert_eq!(r120.observed_live, Some(OdinRefreshRate::Hz120));
        assert_eq!(
            applied_cmds,
            vec![
                "output DSI-1 mode 1080x1920@60Hz",
                "output DSI-1 mode 1080x1920@120Hz",
            ]
        );
        assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);

        // 3. Global 60 Hz -> Auto: restores ODIN3_LAUNCHER_BASELINE_RATE (120 Hz) on both hardware and disk.
        store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .unwrap();
        assert_eq!(live.get(), Some(OdinRefreshRate::Hz60));
        let r_auto = store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Auto,
                true,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("Global Auto must restore 120 Hz baseline");
        assert_eq!(r_auto.target, OdinRefreshRate::Hz120);
        assert_eq!(r_auto.observed_live, Some(OdinRefreshRate::Hz120));
        assert_eq!(live.get(), Some(OdinRefreshRate::Hz120));
        assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);

        // 4. Stale disk baseline=hz60 while live DSI-1 is already 120 Hz: Auto skips redundant modeset
        //    yet STILL rewrites and verifies panel_refresh.json to hz120.
        store.set_baseline(OdinRefreshRate::Hz60).unwrap();
        let mut modeset_calls = 0usize;
        let r_sync = store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Auto,
                true,
                |_| {
                    modeset_calls += 1;
                    Ok(())
                },
                || Some(OdinRefreshRate::Hz120),
            )
            .expect("already-at-mode switch must still persist panel_refresh.json");
        assert_eq!(modeset_calls, 0);
        assert_eq!(r_sync.observed_live, Some(OdinRefreshRate::Hz120));
        assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);

        // 5. Per-game 60 Hz override isolates baseline, and Per-game Auto clears override & restores baseline.
        let r_game = store
            .apply_and_persist_with(
                PanelRefreshScope::PerGame(553420),
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("per-game 60 Hz override must succeed");
        assert_eq!(r_game.target, OdinRefreshRate::Hz60);
        assert_eq!(r_game.observed_live, Some(OdinRefreshRate::Hz60));
        let disk_game = read_config_from_path(&path).unwrap();
        assert_eq!(disk_game.baseline, OdinRefreshRate::Hz120);
        assert_eq!(disk_game.per_game.get(&553420), Some(&OdinRefreshRate::Hz60));

        let r_game_auto = store
            .apply_and_persist_with(
                PanelRefreshScope::PerGame(553420),
                PanelRefreshRequest::Auto,
                true,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("per-game Auto must clear override and restore baseline");
        assert_eq!(r_game_auto.target, OdinRefreshRate::Hz120);
        assert_eq!(r_game_auto.observed_live, Some(OdinRefreshRate::Hz120));
        assert!(read_config_from_path(&path).unwrap().per_game.is_empty());

        // 6. Pre-launch edit (`apply_hardware = false`): persists panel_refresh.json without touching live DSI-1.
        let hw_touched = Cell::new(false);
        let r_pre = store
            .apply_and_persist_with(
                PanelRefreshScope::PerGame(553420),
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                false,
                |_| {
                    hw_touched.set(true);
                    Ok(())
                },
                || {
                    hw_touched.set(true);
                    None
                },
            )
            .expect("pre-launch persist must succeed without touching hardware");
        assert!(!hw_touched.get());
        assert_eq!(r_pre.observed_live, None);
        assert!(r_pre.persisted);
        assert_eq!(
            read_config_from_path(&path).unwrap().per_game.get(&553420),
            Some(&OdinRefreshRate::Hz60)
        );
    }

    #[test]
    fn w94_p02b05_errors_propagate_and_never_corrupt_panel_refresh_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || {
            Some(OdinRefreshRate::Hz120)
        });
        store.set_baseline(OdinRefreshRate::Hz120).unwrap();

        // 1. Invalid AppId(0) rejected explicitly.
        let err = store
            .apply_and_persist_with(
                PanelRefreshScope::PerGame(0),
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |_| panic!("must not call apply for AppId 0"),
                || panic!("must not probe for AppId 0"),
            )
            .unwrap_err();
        assert_eq!(err, PanelRefreshError::InvalidAppId);
        assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);

        // 2. swaymsg refusal propagates ApplyFailed without overwriting panel_refresh.json.
        let err = store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |_| Err("swaymsg rejected output mode command"),
                || Some(OdinRefreshRate::Hz120),
            )
            .unwrap_err();
        assert_eq!(
            err,
            PanelRefreshError::ApplyFailed("swaymsg rejected output mode command")
        );
        assert_eq!(store.baseline(), OdinRefreshRate::Hz120);
        assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);

        // 3. Keep both pre-write samples stable; only the post-command
        // readback stays at 120 Hz or becomes unavailable.
        for bad_readback in [Some(OdinRefreshRate::Hz120), None] {
            let wrote_mode = Cell::new(false);
            let mut writes = Vec::new();
            let err = store
                .apply_and_persist_with(
                    PanelRefreshScope::Global,
                    PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                    true,
                    |rate| {
                        writes.push(rate);
                        wrote_mode.set(true);
                        Ok(())
                    },
                    || {
                        if wrote_mode.get() {
                            bad_readback
                        } else {
                            Some(OdinRefreshRate::Hz120)
                        }
                    },
                )
                .unwrap_err();
            if bad_readback.is_none() {
                assert_eq!(
                    err,
                    PanelRefreshError::ApplyFailed(
                        "refresh change failed; previous mode could not be verified"
                    )
                );
                assert_eq!(writes, [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]);
            } else {
                assert_eq!(
                    err,
                    PanelRefreshError::ReadbackMismatch {
                        requested: OdinRefreshRate::Hz60,
                        observed: bad_readback,
                    }
                );
                assert_eq!(writes, [OdinRefreshRate::Hz60], "old mode already verified");
            }
            assert_eq!(store.baseline(), OdinRefreshRate::Hz120);
            assert_eq!(read_config_from_path(&path).unwrap().baseline, OdinRefreshRate::Hz120);
        }

        // 4. Disk persistence failure rolls back live hardware to previous mode and preserves store.
        let blocker = dir.path().join("blocked-parent");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let blocked_path = blocker.join("panel_refresh.json");
        let mut blocked_store =
            PanelRefreshStore::load_or_init_from_path(blocked_path, || Some(OdinRefreshRate::Hz120));
        let live = Cell::new(Some(OdinRefreshRate::Hz120));
        let mut apply_history = Vec::new();
        let err = blocked_store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |rate| {
                    apply_history.push(rate);
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .unwrap_err();
        assert!(matches!(err, PanelRefreshError::PersistFailed(_)), "got {err:?}");
        assert_eq!(
            apply_history,
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120],
            "failed persistence must roll back hardware to 120 Hz"
        );
        assert_eq!(live.get(), Some(OdinRefreshRate::Hz120));
        assert_eq!(blocked_store.baseline(), OdinRefreshRate::Hz120);
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn w38_panel_readback_change_before_apply_or_noop_issues_no_write() {
        let old = OdinRefreshRate::Hz120;
        let next = OdinRefreshRate::Hz60;
        for (target, observed) in [(old, None), (old, Some(next)), (next, Some(next))] {
            let result = switch_refresh(
                old,
                target,
                &mut |_| panic!("stale mode must not write or roll back"),
                &mut || observed,
            );
            assert_eq!(
                result,
                Err(PanelRefreshError::ApplyFailed(
                    "current panel mode changed or is unavailable; no write",
                )),
            );
        }
        assert_eq!(
            switch_refresh(
                old,
                old,
                &mut |_| panic!("same verified mode must not write"),
                &mut || Some(old),
            ),
            Ok(old),
        );
    }


    #[test]
    fn m52n_rollback_first_old_reply_can_be_stale() {
        use std::cell::{Cell, RefCell};
        use OdinRefreshRate::{Hz60, Hz120};
        // A target never settles; the first rollback probe reports the old
        // mode, then the target appears. A single old receipt is not proof
        // the already-admitted setter has been undone.
        let samples = RefCell::new(std::collections::VecDeque::from([
            Some(Hz120), Some(Hz60), Some(Hz120), Some(Hz120)
        ]));
        let restores = Cell::new(0);
        assert!(restore_refresh(Hz120,
            &mut |rate| { assert_eq!(rate,Hz120); restores.set(restores.get()+1); Ok(()) },
            &mut || samples.borrow_mut().pop_front().flatten()));
        assert_eq!(restores.get(),1);
    }

    #[test]
    fn m52n_managed_refresh_transient_target_is_not_a_persist_receipt() {
        use serde_json::json;
        use std::cell::{Cell, RefCell};
        use OdinRefreshRate::{Hz60, Hz120};

        // One physical roster (not rotated logical geometry), exactly one row
        // per nominal family. An async read can return target then old.
        for (slow, fast) in [(59_940,119_880),(60_000,120_000),(59_940,120_000),(60_000,119_880)] {
            for transform in ["normal","90","270","flipped-90"] {
                for (previous, target, old_mhz, target_mhz) in [
                    (Hz60,Hz120,slow,fast),(Hz120,Hz60,fast,slow)
                ] {
                    let mode = |mhz| json!({"width":1080,"height":1920,"refresh":mhz});
                    let rows = |mhz| json!([{"name":"DSI-1","id":17,"active":true,
                        "power":true,"non_desktop":false,"transform":transform,
                        "current_mode":mode(mhz),"modes":[mode(slow),mode(fast)]}]);
                    let reviewed = SettingsPanelTicket::fixture(&rows(old_mhz),7,9).unwrap();
                    let candidate = PanelRefreshConfig { baseline:previous,..Default::default() };
                    let fence = SwayRefreshFence { reviewed:Some(reviewed),..Default::default() };
                    let live = Cell::new(old_mhz);
                    let pending = RefCell::new(std::collections::VecDeque::<u32>::new());
                    let writes = RefCell::new(Vec::<String>::new());
                    let saves = Cell::new(0);
                    let sample = || fence.accept(SwayPanelReadback::from_outputs(&rows(live.get())));
                    let result = apply_and_persist_candidate_using(
                        Path::new("synthetic-never-opened"), &candidate, PanelRefreshScope::Global,
                        PanelRefreshRequest::Explicit(target), true,
                        |rate| fence.issue_with(sample().unwrap(),rate,||true,|cmd|{
                            writes.borrow_mut().push(cmd.to_owned());
                            if rate == target {
                                *pending.borrow_mut() = [target_mhz, old_mhz].into();
                            } else { live.set(old_mhz); }
                            Ok(())
                        }),
                        || {
                            if let Some(mhz)=pending.borrow_mut().pop_front(){live.set(mhz);}
                            sample()?.transaction_rate()
                        },
                        ||true, |_,_|{ saves.set(saves.get()+1); Ok(()) },
                    );
                    assert_eq!(result, Err(PanelRefreshError::ReadbackMismatch{
                        requested:target, observed:Some(previous)
                    }), "{slow}/{fast}: {transform}");
                    assert_eq!(saves.get(),0);
                    assert_eq!(writes.borrow().len(),1,"old mode steady; no redundant setter");
                    let target_cmd = SwayPanelTiming::from_json(&mode(target_mhz)).unwrap().command();
                    assert_eq!(writes.borrow()[0],target_cmd);
                    assert_eq!(live.get(),old_mhz);
                }
            }
        }
    }

    #[test]
    fn m52n_managed_refresh_repeated_reads_are_exact_or_fail_closed() {
        use serde_json::json;
        use std::cell::{Cell, RefCell};
        use OdinRefreshRate::{Hz60, Hz120};
        for (stable, invalid_rotation) in [(true,false),(false,false),(false,true)] {
            let mode = |mhz| json!({"width":1080,"height":1920,"refresh":mhz});
            let rows = |mhz,transform| json!([{"name":"DSI-1","id":17,"active":true,
                "power":true,"non_desktop":false,"transform":transform,
                "current_mode":mode(mhz),"modes":[mode(59_940),mode(119_880)]}]);
            let old = rows(59_940,"90");
            let target = rows(119_880,"90");
            let rotated = rows(119_880,"normal");
            let ticket = SettingsPanelTicket::fixture(&old,7,9).unwrap();
            let fence = SwayRefreshFence { reviewed:Some(ticket),..Default::default() };
            let current = PanelRefreshConfig {baseline:Hz60,..Default::default()};
            let live = RefCell::new(old.clone());
            let replies = RefCell::new(std::collections::VecDeque::new());
            let writes = Cell::new(0);
            let saves = Cell::new(0);
            let sample = || fence.accept(SwayPanelReadback::from_outputs(&live.borrow()));
            let result=apply_and_persist_candidate_using(
                Path::new("synthetic-never-opened"), &current, PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(Hz120),true,
                |rate| {
                    let Some(l)=sample() else {return Err("scope retired");};
                    fence.issue_with(l,rate,||true,|cmd|{
                        assert_eq!(cmd,"output DSI-1 mode 1080x1920@119.880Hz");
                        writes.set(writes.get()+1);
                        *replies.borrow_mut()=if stable { [target.clone(),target.clone()].into() }
                            else if invalid_rotation { [target.clone(),rotated.clone()].into() }
                            else { [old.clone(),old.clone()].into() };
                        Ok(())
                    })
                }, || {
                    if let Some(row)=replies.borrow_mut().pop_front(){*live.borrow_mut()=row;}
                    sample()?.transaction_rate()
                }, ||true, |_,cfg|{assert_eq!(cfg.baseline,Hz120); saves.set(saves.get()+1); Ok(()) }
            );
            assert_eq!(writes.get(),1);
            if stable {
                assert_eq!(result.unwrap().1,PanelRefreshReceipt{target:Hz120, observed_live:Some(Hz120), persisted:true});
                assert_eq!(saves.get(),1);
            } else {
                assert!(result.is_err());
                assert_eq!(saves.get(),0);
                assert_eq!(fence.retired.get(),invalid_rotation);
            }
        }
    }

    #[test]
    fn w52_checked_manual_refresh_revocation_during_preprobe_blocks_write_and_receipt() {
        use std::cell::Cell;
        let old = OdinRefreshRate::Hz60;
        for target in [old, OdinRefreshRate::Hz120] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("synthetic-panel-refresh.json");
            let original = PanelRefreshConfig { baseline: old, ..Default::default() };
            save_config_verified(&path, &original).unwrap();
            let permit = Cell::new(true);
            let probes = Cell::new(0);
            let result = apply_and_persist_candidate(&path, &original, PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(target), true,
                |_| panic!("revoked second probe must not admit setter, even if it returned old mode"),
                || {
                    probes.set(probes.get() + 1);
                    if probes.get() == 2 { permit.set(false); }
                    Some(old)
                }, || permit.get());
            assert_eq!(result, Err(PanelRefreshError::ApplyFailed("refresh selection superseded")));
            assert_eq!(probes.get(), 2);
            assert_eq!(read_config_from_path(&path).unwrap(), original);
        }
    }

    #[test]
    fn w52_checked_manual_refresh_revoked_after_setter_never_issues_stale_rollback_or_saves() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-panel-refresh.json");
        let old = OdinRefreshRate::Hz60;
        let target = OdinRefreshRate::Hz120;
        let original = PanelRefreshConfig { baseline: target, per_game: [(42, old)].into() };
        save_config_verified(&path, &original).unwrap();
        let current = Cell::new(true);
        let live = Cell::new(Some(old));
        let mut writes = Vec::new();
        let mut probes = 0;
        let result = apply_and_persist_candidate(&path, &original, PanelRefreshScope::PerGame(42),
            PanelRefreshRequest::Auto, true, |rate| {
                writes.push(rate);
                live.set(Some(rate)); // The already admitted command might have taken effect.
                current.set(false); // Drawer/identity/selection retired while awaiting its reply.
                Err("synthetic reply cancelled")
            }, || { probes += 1; live.get() }, || current.get());
        assert_eq!(result, Err(PanelRefreshError::ApplyFailed(
            "refresh superseded; previous mode could not be verified")));
        assert_eq!(writes, [target], "retired worker cannot issue another setter or rollback");
        assert_eq!(probes, 2, "no stale readback can become a receipt");
        assert_eq!(read_config_from_path(&path).unwrap(), original);

        // A fresh, authorized same-target operation must probe actual mode,
        // not assume the previous refusal left hardware unchanged.
        current.set(true);
        let (saved, receipt) = apply_and_persist_candidate(&path, &original,
            PanelRefreshScope::PerGame(42), PanelRefreshRequest::Auto, true,
            |_| panic!("already observed target needs no extra setter"), || live.get(), || current.get()).unwrap();
        assert_eq!(receipt, PanelRefreshReceipt { target, observed_live: Some(target), persisted: true });
        assert_eq!(saved.baseline, target);
        assert!(!saved.per_game.contains_key(&42));
        assert_eq!(read_config_from_path(&path).unwrap(), saved);
    }

    #[test]
    fn w12_panel_unknown_or_partial_apply_and_stale_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("panel_refresh.json");
        let store = PanelRefreshConfig::default();
        let target = PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60);
        assert!(apply_and_persist_candidate(&path, &store, PanelRefreshScope::Global, target,
            true, |_| panic!("unknown old mode"), || None, || true).is_err());
        assert!(!path.exists());
        assert!(apply_and_persist_candidate(&path, &store, PanelRefreshScope::Global, target,
            true, |_| panic!("superseded"), || panic!("superseded"), || false).is_err());
        let live = Cell::new(Some(OdinRefreshRate::Hz120));
        let mut writes = vec![];
        let result = apply_and_persist_candidate(&path, &store, PanelRefreshScope::Global, target, true,
            |rate| { writes.push(rate); live.set(Some(rate)); if rate == OdinRefreshRate::Hz60 { Err("lost ACK") } else { Ok(()) } },
            || live.get(), || true);
        assert_eq!(result.unwrap_err(), PanelRefreshError::ApplyFailed("lost ACK"));
        assert_eq!(writes, [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]);
        assert_eq!(live.get(), Some(OdinRefreshRate::Hz120));
        assert!(!path.exists());
        let duplicate = r#"[{"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":60000}},
            {"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":120000}}]"#;
        assert_eq!(parse_sway_get_outputs_refresh(duplicate, "DSI-1"), None);
    }

    #[test]
    fn w94_p02b05_panel_calibration_modal_compatibility_preserved() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || {
            Some(OdinRefreshRate::Hz120)
        });

        // Verify Sway mode commands stay strictly within the enumerated 60/120 Hz PanelCalibrationModal contract.
        let sway = SwayRefreshApplier::odin3();
        assert_eq!(
            sway.command_for(OdinRefreshRate::Hz60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );
        assert_eq!(
            sway.command_for(OdinRefreshRate::Hz120),
            Ok("output DSI-1 mode 1080x1920@120Hz".to_owned())
        );
        // Never synthesize unsupported 90 Hz or touch panel-calibration write commands.
        assert_eq!(OdinRefreshRate::from_hz(90), None);
        assert_eq!(OdinRefreshRate::from_mhz(90_000), None);

        // Real Odin 3 panel-calibration status JSON remains parseable and read-only across mode switches.
        let cal_raw = r#"{"supported": true, "saved": {"frame_len_120": null, "frame_len_60": null}, "live": {"frame_len_120": 56, "frame_len_60": 2006}, "defaults": {"frame_len_120": 56, "frame_len_60": 2006}}"#;
        let cal_before = PanelCalibrationStatus::parse_json(cal_raw).expect("parse calibration status");
        assert!(cal_before.supported);
        assert!(!cal_before.has_saved_overrides());
        assert_eq!(
            cal_before.format_timing_summary().as_deref(),
            Some("120Hz 56 / 60Hz 2006")
        );

        let live = Cell::new(Some(OdinRefreshRate::Hz120));
        store
            .apply_and_persist_with(
                PanelRefreshScope::Global,
                PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                true,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .unwrap();
        let raw_json = std::fs::read_to_string(&path).unwrap();
        let parsed_val: Value = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(parsed_val["baseline"], Value::String("hz60".to_owned()));
        assert_eq!(parsed_val["per_game"], serde_json::json!({}));

        // Verify live Sway GET_OUTPUTS readback parses both 60.09 Hz and 120.09 Hz real Odin 3 timings.
        let sway_60 = r#"[{"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":60090}}]"#;
        let sway_120 = r#"[{"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":120088}}]"#;
        assert_eq!(
            parse_sway_get_outputs_refresh(sway_60, ODIN3_SWAY_OUTPUT),
            Some(OdinRefreshRate::Hz60)
        );
        assert_eq!(
            parse_sway_get_outputs_refresh(sway_120, ODIN3_SWAY_OUTPUT),
            Some(OdinRefreshRate::Hz120)
        );
        assert_eq!(
            PanelCalibrationStatus::parse_json(cal_raw).expect("parse after switch"),
            cal_before
        );
    }
}

#[cfg(test)]
mod w96_swaymsg_path_tests {
    use super::*;
    use std::cell::Cell;
    use std::ffi::OsStr;

    fn write_dummy_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(path, b"#!/bin/sh\n").expect("write dummy binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod +x");
        }
    }

    #[test]
    fn w96_swaymsg_resolves_bundled_sibling_even_when_path_is_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_sys = tmp.path().join("usr/bin/swaymsg");

        // 1. QA fast-staging layout with PATH="" resolves bundled libexec/sway-rotation/swaymsg.
        let qa_exe_dir = tmp
            .path()
            .join("Applications/.aurora-qa-fast/Aurora-Linux-aarch64");
        let qa_swaymsg = qa_exe_dir.join("libexec/sway-rotation/swaymsg");
        write_dummy_exec(&qa_swaymsg);
        assert_eq!(
            resolve_swaymsg_bin_with(None, Some(&qa_exe_dir), &missing_sys, Some(OsStr::new(""))),
            qa_swaymsg
        );

        // 2. Production /Aurora/ layout with PATH="" resolves bundled libexec/sway-rotation/swaymsg.
        let prod_exe_dir = tmp.path().join("Applications/Aurora");
        let prod_rot = prod_exe_dir.join("libexec/sway-rotation/swaymsg");
        let prod_stock = prod_exe_dir.join("libexec/sway/swaymsg");
        let prod_flat = prod_exe_dir.join("swaymsg");
        write_dummy_exec(&prod_rot);
        write_dummy_exec(&prod_stock);
        write_dummy_exec(&prod_flat);
        assert_eq!(
            resolve_swaymsg_bin_with(None, Some(&prod_exe_dir), &missing_sys, Some(OsStr::new(""))),
            prod_rot
        );

        // 3. Explicit AURORA_SWAYMSG override wins when executable, and invalid override falls through.
        let override_bin = tmp.path().join("override/custom-swaymsg");
        write_dummy_exec(&override_bin);
        assert_eq!(
            resolve_swaymsg_bin_with(
                Some(override_bin.as_os_str()),
                Some(&prod_exe_dir),
                &missing_sys,
                Some(OsStr::new("")),
            ),
            override_bin
        );
        let missing_override = tmp.path().join("override/does-not-exist");
        assert_eq!(
            resolve_swaymsg_bin_with(
                Some(missing_override.as_os_str()),
                Some(&prod_exe_dir),
                &missing_sys,
                Some(OsStr::new("")),
            ),
            prod_rot
        );

        // 4. Priority fallback chain: libexec/sway-rotation -> libexec/sway -> <exe_dir>/swaymsg
        //    -> /usr/bin/swaymsg -> $PATH -> bare "swaymsg".
        std::fs::remove_file(&prod_rot).unwrap();
        assert_eq!(
            resolve_swaymsg_bin_with(None, Some(&prod_exe_dir), &missing_sys, Some(OsStr::new(""))),
            prod_stock
        );

        std::fs::remove_file(&prod_stock).unwrap();
        assert_eq!(
            resolve_swaymsg_bin_with(None, Some(&prod_exe_dir), &missing_sys, Some(OsStr::new(""))),
            prod_flat
        );

        std::fs::remove_file(&prod_flat).unwrap();
        let path_dir = tmp.path().join("custom_path_bin");
        let path_swaymsg = path_dir.join("swaymsg");
        write_dummy_exec(&path_swaymsg);
        let joined_path = std::env::join_paths([&path_dir]).expect("join PATH");

        // System /usr/bin/swaymsg takes precedence over $PATH when present.
        write_dummy_exec(&missing_sys);
        assert_eq!(
            resolve_swaymsg_bin_with(
                None,
                Some(&prod_exe_dir),
                &missing_sys,
                Some(joined_path.as_os_str()),
            ),
            missing_sys
        );

        // Removing /usr/bin/swaymsg falls back to $PATH.
        std::fs::remove_file(&missing_sys).unwrap();
        assert_eq!(
            resolve_swaymsg_bin_with(
                None,
                Some(&prod_exe_dir),
                &missing_sys,
                Some(joined_path.as_os_str()),
            ),
            path_swaymsg
        );

        // With empty PATH and no files anywhere, falls back cleanly to bare "swaymsg".
        assert_eq!(
            resolve_swaymsg_bin_with(None, Some(&prod_exe_dir), &missing_sys, Some(OsStr::new(""))),
            PathBuf::from("swaymsg")
        );

        // Smoke-check process-wide wrapper returns a non-empty path without panicking.
        assert!(!resolve_swaymsg_bin().as_os_str().is_empty());
    }

    #[test]
    fn w96_swaysock_inherits_env_and_falls_back_to_runtime_dir_scan() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let run_dir = tmp.path().join("run_user_1000");
        std::fs::create_dir_all(&run_dir).expect("create runtime dir");

        let env_sock = run_dir.join("sway-ipc.1000.9001.sock");
        // 1. Explicit SWAYSOCK env is inherited directly without scanning.
        assert_eq!(
            resolve_swaysock_with(
                Some(env_sock.as_os_str()),
                Some(&run_dir),
                1000,
                |_, _, _| panic!("must not scan runtime dir when SWAYSOCK env is set"),
            ),
            Some(env_sock)
        );

        // 2. When SWAYSOCK is missing or empty, scan for live sway-ipc.<uid>.*.sock entries,
        //    ignoring other UIDs, malformed names, and stale sockets.
        let other_uid = run_dir.join("sway-ipc.1001.5555.sock");
        let malformed = run_dir.join("sway-ipc.1000.notapid.sock");
        let unrelated = run_dir.join("wayland-0");
        let stale_sock = run_dir.join("sway-ipc.1000.1234.sock");
        let live_sock = run_dir.join("sway-ipc.1000.4242.sock");
        for p in [&other_uid, &malformed, &unrelated, &stale_sock, &live_sock] {
            std::fs::write(p, b"").expect("create fixture entry");
        }

        let found_missing_env =
            resolve_swaysock_with(None, Some(&run_dir), 1000, |_, uid, pid| {
                uid == 1000 && pid == 4242
            });
        assert_eq!(found_missing_env, Some(live_sock.clone()));

        let found_empty_env =
            resolve_swaysock_with(Some(OsStr::new("")), Some(&run_dir), 1000, |_, uid, pid| {
                uid == 1000 && pid == 4242
            });
        assert_eq!(found_empty_env, Some(live_sock));

        // 3. When only stale sockets exist (e.g. under Plasma/KWin), returns None so
        //    kscreen-doctor fallback stays intact.
        let none_live = resolve_swaysock_with(None, Some(&run_dir), 1000, |_, _, _| false);
        assert_eq!(none_live, None);
    }

    #[test]
    fn w96_swaymsg_dsi1_60_120hz_apply_and_readback_use_bundled_sibling_and_swaysock() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let exe_dir = tmp
            .path()
            .join("Applications/.aurora-qa-fast/Aurora-Linux-aarch64");
        let bundled_swaymsg = exe_dir.join("libexec/sway-rotation/swaymsg");
        write_dummy_exec(&bundled_swaymsg);

        let run_dir = tmp.path().join("run_user_1000");
        std::fs::create_dir_all(&run_dir).expect("create runtime dir");
        let discovered_sock = run_dir.join("sway-ipc.1000.7777.sock");
        std::fs::write(&discovered_sock, b"").expect("create sock fixture");

        // Resolve bundled sibling with PATH="" and fallback SWAYSOCK with SWAYSOCK unset.
        let swaymsg = resolve_swaymsg_bin_with(
            None,
            Some(&exe_dir),
            &tmp.path().join("missing/usr/bin/swaymsg"),
            Some(OsStr::new("")),
        );
        assert_eq!(swaymsg, bundled_swaymsg);
        let swaysock = resolve_swaysock_with(None, Some(&run_dir), 1000, |_, uid, pid| {
            uid == 1000 && pid == 7777
        })
        .expect("discovered SWAYSOCK");
        assert_eq!(swaysock, discovered_sock);

        // Verify live readback command (`swaymsg -t get_outputs -r`) uses resolved sibling & SWAYSOCK.
        let probe_cmd = build_sway_get_outputs_command(&swaymsg, Some(&swaysock));
        assert_eq!(probe_cmd.get_program(), bundled_swaymsg.as_os_str());
        assert_eq!(
            probe_cmd.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("-t"), OsStr::new("get_outputs"), OsStr::new("-r")]
        );
        assert!(probe_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("SWAYSOCK") && v == Some(swaysock.as_os_str())));

        // Exercise full 60Hz -> 120Hz -> 60Hz DSI-1 apply + Sway GET_OUTPUTS readback cycle.
        let applier = SwayRefreshApplier::odin3();
        let store_path = tmp.path().join("panel_refresh.json");
        let mut store = PanelRefreshStore::load_or_init_from_path(store_path.clone(), || {
            Some(OdinRefreshRate::Hz120)
        });
        let live_mhz = Cell::new(120_088u32);

        for target in [
            OdinRefreshRate::Hz60,
            OdinRefreshRate::Hz120,
            OdinRefreshRate::Hz60,
        ] {
            let receipt = store
                .apply_and_persist_with(
                    PanelRefreshScope::Global,
                    PanelRefreshRequest::Explicit(target),
                    true,
                    |rate| {
                        let mode_cmd = applier.command_for(rate)?;
                        let cmd = build_sway_apply_mode_command(&swaymsg, Some(&swaysock), &mode_cmd);
                        assert_eq!(cmd.get_program(), bundled_swaymsg.as_os_str());
                        assert_eq!(
                            cmd.get_args().collect::<Vec<_>>(),
                            vec![
                                OsStr::new("-r"),
                                OsStr::new("--"),
                                OsStr::new(&format!("output DSI-1 mode 1080x1920@{}Hz", rate.as_hz())),
                            ]
                        );
                        assert!(cmd.get_envs().any(|(k, v)| {
                            k == OsStr::new("SWAYSOCK") && v == Some(swaysock.as_os_str())
                        }));
                        assert!(sway_mode_accepted(br#"[{"success":true}]"#));
                        live_mhz.set(match rate {
                            OdinRefreshRate::Hz60 => 60_090,
                            OdinRefreshRate::Hz120 => 120_088,
                        });
                        Ok(())
                    },
                    || {
                        let json = format!(
                            r#"[{{"name":"DSI-1","active":true,"current_mode":{{"width":1080,"height":1920,"refresh":{}}}}}]"#,
                            live_mhz.get()
                        );
                        parse_sway_get_outputs_refresh(&json, ODIN3_SWAY_OUTPUT)
                    },
                )
                .expect("60/120Hz DSI-1 switch and readback must succeed");
            assert_eq!(receipt.target, target);
            assert_eq!(receipt.observed_live, Some(target));
            assert!(receipt.persisted);
            assert_eq!(read_config_from_path(&store_path).unwrap().baseline, target);
        }
    }
}
