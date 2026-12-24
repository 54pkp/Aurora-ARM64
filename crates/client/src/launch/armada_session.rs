//! Read-only integration and session-socket handshake for Odin 3's Armada OS.
//!
//! Verified Odin 3 Armada contract:
//! - Session socket: `/run/armada/session.sock` (`srw-rw---- root:armada`),
//!   newline-delimited JSON:
//!   - `{"action":"game_launched","appid":"<digits>"}\n` (uses `SO_PEERCRED` PID)
//!   - `{"action":"reapply_perf"}\n`
//! - Read-only state files (Aurora NEVER mutates these files):
//!   - `/etc/armada/game-tweaks.json`
//!   - `/run/armada/perf-state.json`

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Default Armada session Unix domain socket path on Odin 3.
pub const DEFAULT_SESSION_SOCKET_PATH: &str = "/run/armada/session.sock";

/// Factory read-only Armada tweaks defaults path (overlaid by [`DEFAULT_GAME_TWEAKS_PATH`]).
pub const DEFAULT_FACTORY_GAME_TWEAKS_PATH: &str = "/usr/share/armada/game-tweaks.json";

/// Default read-only Armada per-game tweaks configuration path.
pub const DEFAULT_GAME_TWEAKS_PATH: &str = "/etc/armada/game-tweaks.json";

/// Environment variable consumed by Mesa Turnip to control SYSMEM/GMEM and debug flags.
pub const ENV_TU_DEBUG: &str = "TU_DEBUG";

/// Upper bound on read-only `game-tweaks.json` file size (512 KiB).
const MAX_GAME_TWEAKS_BYTES: u64 = 512 * 1024;

/// Upper bound on a `TU_DEBUG` environment string length.
const MAX_TU_DEBUG_LEN: usize = 8192;

/// Default read-only Armada live performance state path.
pub const DEFAULT_PERF_STATE_PATH: &str = "/run/armada/perf-state.json";

/// Default bounded timeout for session socket notifications.
pub const DEFAULT_NOTIFY_TIMEOUT: Duration = Duration::from_millis(200);

/// Hard upper bound for session socket notifications so game launch never stalls.
pub const MAX_NOTIFY_TIMEOUT: Duration = Duration::from_millis(250);

/// Messages accepted by `/run/armada/session.sock` as newline-delimited JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionSocketMessage {
    /// Notifies Armada that a game process has launched.
    ///
    /// Armada identifies the launched process using `SO_PEERCRED` on the Unix
    /// socket connection, and expects `"appid"` as decimal string digits.
    GameLaunched { app_id: u32 },
    /// Requests Armada to re-apply live performance settings.
    ReapplyPerf,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum WireSessionMessage {
    GameLaunched { appid: String },
    ReapplyPerf,
}

impl SessionSocketMessage {
    /// Serialize this message into Armada's exact newline-delimited JSON wire format.
    pub fn to_json_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_else(|_| match self {
            Self::GameLaunched { app_id } => {
                format!(r#"{{"action":"game_launched","appid":"{app_id}"}}"#)
            }
            Self::ReapplyPerf => r#"{"action":"reapply_perf"}"#.to_string(),
        });
        line.push('\n');
        line
    }

    /// Serialize this message into UTF-8 bytes ready for socket transmission.
    pub fn to_wire_bytes(&self) -> Vec<u8> {
        self.to_json_line().into_bytes()
    }
}

impl Serialize for SessionSocketMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::GameLaunched { app_id } => WireSessionMessage::GameLaunched {
                appid: app_id.to_string(),
            },
            Self::ReapplyPerf => WireSessionMessage::ReapplyPerf,
        };
        wire.serialize(serializer)
    }
}

/// Non-fatal outcome of attempting to notify `/run/armada/session.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyOutcome {
    /// The newline-delimited JSON message was delivered and flushed.
    Delivered,
    /// The socket file does not exist (e.g. non-Armada Linux or service inactive).
    SocketAbsent,
    /// Connecting or writing exceeded the bounded timeout.
    TimedOut,
    /// The process lacks permission to connect to the socket (e.g. not in `armada` group).
    PermissionDenied,
    /// Another non-fatal I/O error occurred (e.g. stale socket / connection refused).
    IoError(String),
    /// Non-Unix platform (e.g. Windows): Unix domain sockets are not available.
    UnsupportedPlatform,
}

impl NotifyOutcome {
    /// Returns `true` if the notification was delivered to Armada.
    pub fn is_delivered(&self) -> bool {
        matches!(self, Self::Delivered)
    }
}

/// Clamp a caller-supplied timeout into a strict non-zero `<= 250ms` window.
fn bounded_timeout(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        Duration::from_millis(1)
    } else {
        timeout.min(MAX_NOTIFY_TIMEOUT)
    }
}

/// Send a single newline-delimited JSON message to Armada's default session socket
/// (`/run/armada/session.sock`) with a bounded non-stalling timeout.
pub fn notify_armada_session(msg: &SessionSocketMessage) -> NotifyOutcome {
    notify_armada_session_unix(
        Path::new(DEFAULT_SESSION_SOCKET_PATH),
        msg,
        DEFAULT_NOTIFY_TIMEOUT,
    )
}

/// Send a newline-delimited JSON message to an Armada Unix domain socket with
/// strictly bounded timeouts (`<= 250ms`).
///
/// Gracefully returns [`NotifyOutcome::SocketAbsent`] when `socket_path` does
/// not exist so game launch never fails or stalls on non-Armada systems.
#[cfg(unix)]
pub fn notify_armada_session_unix(
    socket_path: &Path,
    msg: &SessionSocketMessage,
    timeout: Duration,
) -> NotifyOutcome {
    use std::io::{ErrorKind, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    let limit = bounded_timeout(timeout);
    let deadline = Instant::now() + limit;

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(err) => return classify_io_error(err),
    };

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return NotifyOutcome::TimedOut;
    }

    let _ = stream.set_write_timeout(Some(remaining));
    let _ = stream.set_read_timeout(Some(remaining));

    let payload = msg.to_wire_bytes();
    let mut written = 0usize;
    while written < payload.len() {
        let now = Instant::now();
        if now >= deadline {
            return NotifyOutcome::TimedOut;
        }
        let _ = stream.set_write_timeout(Some(deadline.saturating_duration_since(now)));
        match stream.write(&payload[written..]) {
            Ok(0) => {
                return NotifyOutcome::IoError("socket closed before full write".to_string());
            }
            Ok(n) => {
                written += n;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return classify_io_error(err),
        }
    }

    if let Err(err) = stream.flush() {
        return classify_io_error(err);
    }

    let _ = stream.shutdown(Shutdown::Write);
    NotifyOutcome::Delivered
}

#[cfg(unix)]
fn classify_io_error(err: std::io::Error) -> NotifyOutcome {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::NotFound => NotifyOutcome::SocketAbsent,
        ErrorKind::PermissionDenied => NotifyOutcome::PermissionDenied,
        ErrorKind::TimedOut | ErrorKind::WouldBlock => NotifyOutcome::TimedOut,
        _ => NotifyOutcome::IoError(err.to_string()),
    }
}

/// Non-Unix stub for [`notify_armada_session_unix`].
#[cfg(not(unix))]
pub fn notify_armada_session_unix(
    socket_path: &Path,
    msg: &SessionSocketMessage,
    timeout: Duration,
) -> NotifyOutcome {
    let _ = (socket_path, msg, bounded_timeout(timeout));
    NotifyOutcome::UnsupportedPlatform
}

/// Pre-built Armada `game_launched` notification safe to execute inside
/// `CommandExt::pre_exec` (between `fork()` and `execve()`).
///
/// All path validation, `sockaddr_un` packing, and JSON serialization happen
/// in the parent process before `fork()` so [`Self::send_pre_exec`] invokes
/// only async-signal-safe POSIX syscalls (`socket`, `setsockopt`, `connect`,
/// `write`, `read`, `close`).
#[cfg(unix)]
#[derive(Clone)]
pub struct PreparedGameLaunchNotify {
    sockaddr: libc::sockaddr_un,
    socklen: libc::socklen_t,
    payload: Vec<u8>,
    timeout: libc::timeval,
}

#[cfg(unix)]
impl PreparedGameLaunchNotify {
    /// Prepare a `game_launched` notification targeting `socket_path` with
    /// [`DEFAULT_NOTIFY_TIMEOUT`]. Returns `None` if `app_id == 0` or the
    /// socket path is empty, contains interior NUL bytes, or exceeds
    /// `sockaddr_un::sun_path`.
    pub fn new(socket_path: &Path, app_id: u32) -> Option<Self> {
        Self::with_timeout(socket_path, app_id, DEFAULT_NOTIFY_TIMEOUT)
    }

    /// Prepare a `game_launched` notification targeting
    /// [`DEFAULT_SESSION_SOCKET_PATH`] (`/run/armada/session.sock`).
    pub fn for_default_socket(app_id: u32) -> Option<Self> {
        Self::new(Path::new(DEFAULT_SESSION_SOCKET_PATH), app_id)
    }

    /// Prepare a `game_launched` notification targeting `socket_path` with a
    /// bounded timeout (`<= MAX_NOTIFY_TIMEOUT`).
    pub fn with_timeout(socket_path: &Path, app_id: u32, timeout: Duration) -> Option<Self> {
        use std::os::unix::ffi::OsStrExt;

        if app_id == 0 {
            return None;
        }
        let path_bytes = socket_path.as_os_str().as_bytes();
        // SAFETY: `libc::sockaddr_un` is a C POD struct where all-zero is valid.
        let mut sockaddr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if path_bytes.is_empty()
            || path_bytes.contains(&0)
            || path_bytes.len() >= sockaddr.sun_path.len()
        {
            return None;
        }
        sockaddr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (dst, &src) in sockaddr.sun_path.iter_mut().zip(path_bytes.iter()) {
            *dst = src as libc::c_char;
        }
        let socklen = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
            as libc::socklen_t;

        let limit = bounded_timeout(timeout);
        let timeout = libc::timeval {
            tv_sec: limit.as_secs() as libc::time_t,
            tv_usec: limit.subsec_micros() as libc::suseconds_t,
        };
        let payload = SessionSocketMessage::GameLaunched { app_id }.to_wire_bytes();

        Some(Self {
            sockaddr,
            socklen,
            payload,
            timeout,
        })
    }

    /// Deliver the pre-serialized `game_launched` payload using strictly
    /// async-signal-safe `libc` syscalls so Armada's `SO_PEERCRED` records
    /// the spawned child PID rather than Aurora's PID.
    ///
    /// Never allocates, never locks, never logs, and never fails game launch
    /// when the socket is absent, busy, or unreachable.
    ///
    /// # Safety
    /// Intended for `CommandExt::pre_exec` (post-`fork`, pre-`exec`) or direct
    /// Unix process invocation on a valid `PreparedGameLaunchNotify`.
    pub unsafe fn send_pre_exec(&self) {
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly",
        ))]
        let sock_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly",
        )))]
        let sock_type = libc::SOCK_STREAM;

        // SAFETY: All calls below are async-signal-safe POSIX syscalls operating
        // exclusively on stack buffers and immutable pre-fork fields of `self`.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, sock_type, 0);
            if fd < 0 {
                return;
            }
            let tv_ptr = (&self.timeout as *const libc::timeval).cast::<libc::c_void>();
            let tv_len = std::mem::size_of::<libc::timeval>() as libc::socklen_t;
            let _ = libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, tv_ptr, tv_len);
            let _ = libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, tv_ptr, tv_len);

            let addr_ptr = (&self.sockaddr as *const libc::sockaddr_un).cast::<libc::sockaddr>();
            let mut rc = libc::connect(fd, addr_ptr, self.socklen);
            while rc < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
            {
                rc = libc::connect(fd, addr_ptr, self.socklen);
            }
            if rc < 0 {
                libc::close(fd);
                return;
            }

            let mut written = 0usize;
            let total = self.payload.len();
            while written < total {
                let ptr = self.payload.as_ptr().add(written).cast::<libc::c_void>();
                let n = libc::write(fd, ptr, total - written);
                if n > 0 {
                    written += n as usize;
                } else if n < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                {
                    continue;
                } else {
                    libc::close(fd);
                    return;
                }
            }

            // Bounded single read ack (up to 64 B) so `armada-control` completes
            // `SO_PEERCRED` + `pidfd_open(child_pid)` before `execve` replaces
            // the child image, strictly bounded by `SO_RCVTIMEO`.
            let mut ack = [0u8; 64];
            loop {
                let n = libc::read(fd, ack.as_mut_ptr().cast::<libc::c_void>(), ack.len());
                if n < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                {
                    continue;
                }
                break;
            }

            libc::close(fd);
        }
    }
}

/// HDR setting value in Armada's `game-tweaks.json` or `perf-state.json`.
///
/// Armada uses string modes (`"game"`, `"auto"`, `"off"`), while older or
/// simplified configs may use booleans (`true` / `false`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArmadaHdrSetting {
    Bool(bool),
    Mode(String),
}

impl ArmadaHdrSetting {
    /// Returns `true` when this setting enables HDR or Auto-HDR.
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Bool(v) => *v,
            Self::Mode(mode) => !matches!(
                mode.trim().to_ascii_lowercase().as_str(),
                "" | "off" | "false" | "0" | "disabled" | "none"
            ),
        }
    }

    /// Format a compact localized label for UI badge display.
    pub fn format_label(&self, zh_cn: bool) -> Option<String> {
        match self {
            Self::Bool(true) => Some("HDR".to_string()),
            Self::Bool(false) => Some(if zh_cn { "HDR 关闭" } else { "HDR Off" }.to_string()),
            Self::Mode(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return None;
                }
                match trimmed.to_ascii_lowercase().as_str() {
                    "auto" => Some(if zh_cn { "自动 HDR" } else { "Auto HDR" }.to_string()),
                    "game" | "on" | "true" => {
                        Some(if zh_cn { "游戏 HDR" } else { "Game HDR" }.to_string())
                    }
                    "off" | "false" | "disabled" => {
                        Some(if zh_cn { "HDR 关闭" } else { "HDR Off" }.to_string())
                    }
                    _ => Some(format!("HDR {trimmed}")),
                }
            }
        }
    }
}

/// Deserialize an optional CPU core list from either a cpulist string (`"2-7"`)
/// or an array of integer core IDs (`[2, 3, 4]`).
fn deserialize_opt_cpulist<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(serde_json::Value::Array(items)) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                if let Some(n) = item.as_u64() {
                    parts.push(n.to_string());
                } else if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_string());
                    }
                }
            }
            if parts.is_empty() {
                Ok(None)
            } else {
                Ok(Some(parts.join(",")))
            }
        }
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Ok(None),
    }
}

/// Deserialize an optional string that may appear as either a JSON string or integer.
fn deserialize_opt_string_or_u64<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Ok(None),
    }
}

/// Deserialize an optional key-value map where values may be JSON strings,
/// booleans, or numbers, converting scalar values to strings and skipping nulls.
fn deserialize_opt_string_map<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                match v {
                    serde_json::Value::String(s) => {
                        out.insert(k, s);
                    }
                    serde_json::Value::Bool(b) => {
                        out.insert(k, b.to_string());
                    }
                    serde_json::Value::Number(n) => {
                        out.insert(k, n.to_string());
                    }
                    serde_json::Value::Null => {}
                    other => {
                        out.insert(k, other.to_string());
                    }
                }
            }
            Ok(Some(out))
        }
        Some(_) => Ok(None),
    }
}

/// Turnip Vulkan rendering path selector (`TU_DEBUG` `sysmem` / `gmem` / `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnipRenderPath {
    Auto,
    Sysmem,
    Gmem,
}

impl TurnipRenderPath {
    /// Parse a Turnip rendering path label (`"auto"`, `"default"`, `"sysmem"`, `"gmem"`).
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Some(Self::Auto),
            "sysmem" => Some(Self::Sysmem),
            "gmem" => Some(Self::Gmem),
            _ => None,
        }
    }

    /// Return the canonical lowercase Mesa Turnip `TU_DEBUG` selector token, if forced.
    pub const fn as_tu_debug_flag(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Sysmem => Some("sysmem"),
            Self::Gmem => Some("gmem"),
        }
    }
}

/// Normalized representation of a `TU_DEBUG` token string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTuDebug {
    /// Canonical comma-separated deduplicated token list.
    pub value: String,
    /// Unambiguous rendering path (`None` if both `sysmem` and `gmem` were present).
    pub mode: Option<TurnipRenderPath>,
    /// `true` if `noubwc` was removed to protect UBWC direct scanout.
    pub stripped_noubwc: bool,
    /// `true` if conflicting `sysmem` and `gmem` tokens appeared together.
    pub had_conflicting_selectors: bool,
}

/// Resolved Turnip `TU_DEBUG` launch directive derived from `game-tweaks.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnipTuDebugDirective {
    /// Neither global nor per-game tweaks configure `TU_DEBUG` for this app.
    Unchanged,
    /// Explicitly unset `TU_DEBUG` in the child environment (e.g. `"TU_DEBUG": null`).
    Remove,
    /// Explicitly force Turnip auto selection (e.g. `"TU_DEBUG": ""` or `turnipRenderPath: "auto"`).
    ForceAuto,
    /// Apply normalized `TU_DEBUG` tokens onto the child launch environment.
    Apply {
        value: String,
        mode: Option<TurnipRenderPath>,
        stripped_noubwc: bool,
        had_conflicting_selectors: bool,
    },
}

/// Provenance of a [`TurnipTuDebugResolution`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnipTweakSource {
    None,
    Global,
    PerGame,
}

/// End-to-end Turnip `TU_DEBUG` resolution record for one game launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnipTuDebugResolution {
    pub app_id: u32,
    pub source: TurnipTweakSource,
    pub directive: TurnipTuDebugDirective,
}

/// Split a `TU_DEBUG` value into non-empty tokens on commas and whitespace
/// (matching Mesa Turnip's `debug_control` parser).
pub fn parse_tu_debug_tokens(value: &str) -> Vec<&str> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|tok| !tok.is_empty())
        .collect()
}

/// Strip `noubwc` (case-insensitive) from a tweak/inherited `TU_DEBUG` string
/// so Qualcomm UBWC direct scanout is preserved on SM8750 `msm_dpu`.
pub fn sanitize_tu_debug_for_scanout(value: &str) -> (String, bool) {
    let mut kept = Vec::new();
    let mut stripped = false;
    for tok in parse_tu_debug_tokens(value) {
        if tok.eq_ignore_ascii_case("noubwc") {
            stripped = true;
        } else {
            kept.push(tok);
        }
    }
    if stripped {
        (kept.join(","), true)
    } else {
        (value.to_owned(), false)
    }
}

/// Normalize, deduplicate, and optionally UBWC-sanitize a `TU_DEBUG` string.
///
/// - Canonicalizes `sysmem` / `gmem` to lowercase (required by Mesa Turnip).
/// - Drops bare `"auto"` sentinel tokens (not a Mesa Turnip flag).
/// - Deduplicates repeated tokens case-insensitively without losing unrelated flags.
/// - Drops both selectors if conflicting `sysmem` and `gmem` appear together.
pub fn normalize_tu_debug_tokens(value: &str, strip_noubwc: bool) -> NormalizedTuDebug {
    let tokens = parse_tu_debug_tokens(value);
    let mut has_sysmem = false;
    let mut has_gmem = false;
    for &tok in &tokens {
        if tok.eq_ignore_ascii_case("sysmem") {
            has_sysmem = true;
        } else if tok.eq_ignore_ascii_case("gmem") {
            has_gmem = true;
        }
    }
    let had_conflicting_selectors = has_sysmem && has_gmem;
    let mode = if had_conflicting_selectors {
        None
    } else if has_sysmem {
        Some(TurnipRenderPath::Sysmem)
    } else if has_gmem {
        Some(TurnipRenderPath::Gmem)
    } else {
        Some(TurnipRenderPath::Auto)
    };

    let mut out: Vec<String> = Vec::new();
    let mut seen_lower: BTreeSet<String> = BTreeSet::new();
    let mut stripped_noubwc = false;

    for tok in tokens {
        if tok.eq_ignore_ascii_case("auto") {
            continue;
        }
        if tok.eq_ignore_ascii_case("sysmem") || tok.eq_ignore_ascii_case("gmem") {
            continue;
        }
        if strip_noubwc && tok.eq_ignore_ascii_case("noubwc") {
            stripped_noubwc = true;
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if seen_lower.insert(lower) {
            out.push(tok.to_owned());
        }
    }

    if let Some(flag) = mode.and_then(TurnipRenderPath::as_tu_debug_flag) {
        out.push(flag.to_owned());
    }

    NormalizedTuDebug {
        value: out.join(","),
        mode,
        stripped_noubwc,
        had_conflicting_selectors,
    }
}

/// Cleanly switch the Turnip rendering path (`sysmem` / `gmem` / `auto`) on an
/// existing `TU_DEBUG` string without losing or duplicating unrelated flags.
pub fn switch_tu_debug_mode(
    existing: Option<&str>,
    target: TurnipRenderPath,
    strip_noubwc: bool,
) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut seen_lower: BTreeSet<String> = BTreeSet::new();
    if let Some(raw) = existing {
        for tok in parse_tu_debug_tokens(raw) {
            if tok.eq_ignore_ascii_case("sysmem")
                || tok.eq_ignore_ascii_case("gmem")
                || tok.eq_ignore_ascii_case("auto")
            {
                continue;
            }
            if strip_noubwc && tok.eq_ignore_ascii_case("noubwc") {
                continue;
            }
            let lower = tok.to_ascii_lowercase();
            if seen_lower.insert(lower) {
                out.push(tok.to_owned());
            }
        }
    }
    if let Some(flag) = target.as_tu_debug_flag() {
        out.push(flag.to_owned());
    }
    out.join(",")
}

/// Returns `true` if `value` contains an explicit `sysmem` or `gmem` token
/// (case-insensitive).
pub fn tu_debug_has_render_selector(value: &str) -> bool {
    parse_tu_debug_tokens(value)
        .iter()
        .any(|tok| tok.eq_ignore_ascii_case("sysmem") || tok.eq_ignore_ascii_case("gmem"))
}

/// Merge an overlay `TU_DEBUG` value on top of a base `TU_DEBUG` value without
/// losing unrelated flags or introducing duplicate/conflicting selectors.
///
/// - Unrelated flags from `base` and `overlay` are preserved in order and
///   deduplicated case-insensitively.
/// - If `overlay` specifies `sysmem` or `gmem`, it cleanly replaces any
///   opposing selector from `base`.
/// - If `overlay` has no selector (e.g. unrelated debug flags only), any
///   unambiguous selector from `base` is preserved.
pub fn merge_tu_debug_values(
    base: Option<&str>,
    overlay: &str,
    strip_overlay_noubwc: bool,
    strip_base_noubwc: bool,
) -> String {
    let norm_base = base.map(|raw| normalize_tu_debug_tokens(raw, strip_base_noubwc));
    let norm_overlay = normalize_tu_debug_tokens(overlay, strip_overlay_noubwc);

    let selector = match norm_overlay.mode {
        Some(TurnipRenderPath::Sysmem) => Some(TurnipRenderPath::Sysmem),
        Some(TurnipRenderPath::Gmem) => Some(TurnipRenderPath::Gmem),
        Some(TurnipRenderPath::Auto) => norm_base
            .as_ref()
            .and_then(|b| b.mode)
            .filter(|m| *m != TurnipRenderPath::Auto),
        None => None,
    };

    let mut out: Vec<String> = Vec::new();
    let mut seen_lower: BTreeSet<String> = BTreeSet::new();

    for source in [
        norm_base.as_ref().map(|b| b.value.as_str()),
        Some(norm_overlay.value.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        for tok in parse_tu_debug_tokens(source) {
            if tok.eq_ignore_ascii_case("sysmem")
                || tok.eq_ignore_ascii_case("gmem")
                || tok.eq_ignore_ascii_case("auto")
            {
                continue;
            }
            let lower = tok.to_ascii_lowercase();
            if seen_lower.insert(lower) {
                out.push(tok.to_owned());
            }
        }
    }

    if let Some(flag) = selector.and_then(TurnipRenderPath::as_tu_debug_flag) {
        out.push(flag.to_owned());
    }

    out.join(",")
}

fn validate_tu_debug_string(raw: &str) -> Result<(), String> {
    if raw.len() > MAX_TU_DEBUG_LEN {
        return Err("TU_DEBUG exceeds maximum length".to_string());
    }
    if raw.contains('\0') || raw.chars().any(|c| c.is_control() && c != '\t') {
        return Err("TU_DEBUG contains invalid control characters".to_string());
    }
    Ok(())
}

fn deserialize_opt_trimmed_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            if s.contains('\0') || s.chars().any(|c| c.is_control() && c != '\t') {
                return Err(serde::de::Error::custom("control character in string field"));
            }
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(serde::de::Error::custom("expected string or null")),
    }
}

fn deserialize_opt_tu_debug_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            validate_tu_debug_string(&s).map_err(serde::de::Error::custom)?;
            Ok(Some(s))
        }
        Some(_) => Err(serde::de::Error::custom("TU_DEBUG value must be string or null")),
    }
}

fn deserialize_opt_env_map<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let is_tu = k.eq_ignore_ascii_case(ENV_TU_DEBUG);
                match v {
                    serde_json::Value::String(s) => {
                        if is_tu {
                            validate_tu_debug_string(&s).map_err(serde::de::Error::custom)?;
                        }
                        out.insert(k, s);
                    }
                    serde_json::Value::Null => {}
                    serde_json::Value::Bool(b) if !is_tu => {
                        out.insert(k, b.to_string());
                    }
                    serde_json::Value::Number(n) if !is_tu => {
                        out.insert(k, n.to_string());
                    }
                    other if !is_tu => {
                        out.insert(k, other.to_string());
                    }
                    _ => {
                        return Err(serde::de::Error::custom(
                            "env.TU_DEBUG must be a string or null",
                        ));
                    }
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(serde::de::Error::custom("env must be a JSON object")),
    }
}

/// Read-only representation of a single tweak entry from `/etc/armada/game-tweaks.json`.
///
/// Unknown fields in the JSON file are ignored for forward compatibility.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmadaGameTweak {
    /// Whether this per-game entry is active (`None` or `Some(true)` = active).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// CPU affinity core list for the game process (e.g. `"2-7"`).
    #[serde(default, deserialize_with = "deserialize_opt_cpulist")]
    pub cores: Option<String>,
    /// CPU affinity core list for Gamescope (e.g. `"0-1"`).
    #[serde(
        default,
        rename = "gamescopeCores",
        alias = "gamescope_cores",
        deserialize_with = "deserialize_opt_cpulist"
    )]
    pub gamescope_cores: Option<String>,
    /// Process nice value (`-20..=19`).
    #[serde(default)]
    pub nice: Option<i32>,
    /// Optional Gamescope process nice value.
    #[serde(default, rename = "gamescopeNice", alias = "gamescope_nice")]
    pub gamescope_nice: Option<i32>,
    /// Optional CPU scheduler override (e.g. `"lavd"`, `"eevdf"`).
    #[serde(default)]
    pub scheduler: Option<String>,
    /// FEX preset profile name (e.g. `"default"`, `"performance"`).
    #[serde(default, rename = "fexProfile", alias = "fex_profile")]
    pub fex_profile: Option<String>,
    /// Optional custom FEX key-value knobs.
    #[serde(
        default,
        rename = "fexConfig",
        alias = "fex_config",
        deserialize_with = "deserialize_opt_string_map"
    )]
    pub fex_config: Option<BTreeMap<String, String>>,
    /// Turnip Vulkan driver identifier (e.g. `"builtin:turnip-25"`, `"user:custom"`).
    #[serde(default, rename = "turnipDriver", alias = "turnip_driver")]
    pub turnip_driver: Option<String>,
    /// Optional Turnip render path selector (`"auto"`, `"sysmem"`, `"gmem"`).
    #[serde(
        default,
        rename = "turnipRenderPath",
        alias = "turnip_render_path",
        alias = "turnipMode",
        alias = "turnip_mode",
        deserialize_with = "deserialize_opt_trimmed_string"
    )]
    pub turnip_render_path: Option<String>,
    /// Optional direct `TU_DEBUG` knob outside `"env"` (`tuDebug` / `tu_debug`).
    #[serde(
        default,
        rename = "tuDebug",
        alias = "tu_debug",
        deserialize_with = "deserialize_opt_tu_debug_string"
    )]
    pub tu_debug: Option<String>,
    /// Optional per-entry `"env"` overrides (including `TU_DEBUG`).
    #[serde(default, deserialize_with = "deserialize_opt_env_map")]
    pub env: Option<BTreeMap<String, String>>,
    /// Environment keys explicitly assigned JSON `null` in `"env"` (masking global/inherited keys).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub env_masked: BTreeSet<String>,
    /// HDR mode (`"game"`, `"auto"`, `"off"`, or boolean).
    #[serde(default)]
    pub hdr: Option<ArmadaHdrSetting>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EntryTuDebug {
    None,
    Masked,
    ExplicitAuto,
    RenderPath(TurnipRenderPath),
    Value(String),
}

impl ArmadaGameTweak {
    /// Returns `true` if this entry is enabled (`enabled != Some(false)`).
    pub fn is_enabled(&self) -> bool {
        self.enabled != Some(false)
    }

    /// Returns `true` if at least one user-visible tweak knob is configured.
    pub fn has_any_tweak(&self) -> bool {
        self.cores.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self
                .gamescope_cores
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.nice.is_some()
            || self
                .fex_profile
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.fex_config.as_ref().is_some_and(|m| !m.is_empty())
            || self
                .turnip_driver
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .turnip_render_path
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.tu_debug.is_some()
            || self.env.as_ref().is_some_and(|m| !m.is_empty())
            || !self.env_masked.is_empty()
            || self.hdr.is_some()
    }

    fn raw_env_tu_debug(&self) -> Option<&str> {
        let env = self.env.as_ref()?;
        if let Some(exact) = env.get(ENV_TU_DEBUG) {
            return Some(exact.as_str());
        }
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(ENV_TU_DEBUG))
            .map(|(_, v)| v.as_str())
    }

    fn is_tu_debug_masked(&self) -> bool {
        self.env_masked
            .iter()
            .any(|k| k.eq_ignore_ascii_case(ENV_TU_DEBUG))
    }

    fn extract_tu_debug(&self) -> EntryTuDebug {
        if self.is_tu_debug_masked() && self.raw_env_tu_debug().is_none() {
            return EntryTuDebug::Masked;
        }
        let parsed_path = self
            .turnip_render_path
            .as_deref()
            .and_then(TurnipRenderPath::parse_str);
        if let Some(raw) = self.raw_env_tu_debug() {
            if raw.trim().is_empty() {
                return EntryTuDebug::ExplicitAuto;
            }
            if let Some(path_mode) = parsed_path
                && !tu_debug_has_render_selector(raw)
                && path_mode != TurnipRenderPath::Auto
            {
                return EntryTuDebug::Value(switch_tu_debug_mode(Some(raw), path_mode, false));
            }
            return EntryTuDebug::Value(raw.to_owned());
        }
        if let Some(raw) = self.tu_debug.as_deref() {
            if raw.trim().is_empty() {
                return EntryTuDebug::ExplicitAuto;
            }
            if let Some(path_mode) = parsed_path
                && !tu_debug_has_render_selector(raw)
                && path_mode != TurnipRenderPath::Auto
            {
                return EntryTuDebug::Value(switch_tu_debug_mode(Some(raw), path_mode, false));
            }
            return EntryTuDebug::Value(raw.to_owned());
        }
        if let Some(path_mode) = parsed_path {
            return EntryTuDebug::RenderPath(path_mode);
        }
        EntryTuDebug::None
    }

    /// Merge `self` (per-game overrides) on top of `base` (global defaults).
    pub fn merged_over(&self, base: &Self) -> Self {
        let mut merged_env = base.env.clone().unwrap_or_default();
        let mut merged_masked = base.env_masked.clone();

        for masked_key in &self.env_masked {
            let is_tu = masked_key.eq_ignore_ascii_case(ENV_TU_DEBUG);
            merged_env.retain(|k, _| {
                if is_tu {
                    !k.eq_ignore_ascii_case(ENV_TU_DEBUG)
                } else {
                    k != masked_key
                }
            });
            merged_masked.insert(masked_key.clone());
        }
        if let Some(own_env) = &self.env {
            for (k, v) in own_env {
                if k.eq_ignore_ascii_case(ENV_TU_DEBUG) {
                    merged_env.retain(|existing, _| !existing.eq_ignore_ascii_case(ENV_TU_DEBUG));
                    merged_masked.retain(|existing| !existing.eq_ignore_ascii_case(ENV_TU_DEBUG));
                } else {
                    merged_masked.remove(k);
                }
                merged_env.insert(k.clone(), v.clone());
            }
        }
        let env = if base.env.is_some() || self.env.is_some() || !merged_env.is_empty() {
            Some(merged_env)
        } else {
            None
        };

        Self {
            enabled: self.enabled.or(base.enabled),
            cores: self.cores.clone().or_else(|| base.cores.clone()),
            gamescope_cores: self
                .gamescope_cores
                .clone()
                .or_else(|| base.gamescope_cores.clone()),
            nice: self.nice.or(base.nice),
            gamescope_nice: self.gamescope_nice.or(base.gamescope_nice),
            scheduler: self.scheduler.clone().or_else(|| base.scheduler.clone()),
            fex_profile: self
                .fex_profile
                .clone()
                .or_else(|| base.fex_profile.clone()),
            fex_config: self.fex_config.clone().or_else(|| base.fex_config.clone()),
            turnip_driver: self
                .turnip_driver
                .clone()
                .or_else(|| base.turnip_driver.clone()),
            turnip_render_path: self
                .turnip_render_path
                .clone()
                .or_else(|| base.turnip_render_path.clone()),
            tu_debug: self.tu_debug.clone().or_else(|| base.tu_debug.clone()),
            env,
            env_masked: merged_masked,
            hdr: self.hdr.clone().or_else(|| base.hdr.clone()),
        }
    }

    /// Format a compact read-only badge string for Game Properties UI display.
    ///
    /// Returns an empty string when no Armada tweaks are present.
    pub fn format_tweak_badge(&self, zh_cn: bool) -> String {
        if !self.is_enabled() {
            return if zh_cn {
                "Armada 调优已禁用".to_string()
            } else {
                "Armada tweaks disabled".to_string()
            };
        }

        let mut parts: Vec<String> = Vec::new();

        if let Some(cores) = self.cores.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if zh_cn {
                parts.push(format!("核心 {cores}"));
            } else {
                parts.push(format!("CPU {cores}"));
            }
        }

        if let Some(gs_cores) = self
            .gamescope_cores
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if zh_cn {
                parts.push(format!("Gamescope {gs_cores}"));
            } else {
                parts.push(format!("GS {gs_cores}"));
            }
        }

        if let Some(nice) = self.nice {
            parts.push(format!("Nice {nice}"));
        }

        if let Some(profile) = self
            .fex_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("FEX {profile}"));
        } else if self.fex_config.as_ref().is_some_and(|m| !m.is_empty()) {
            parts.push(if zh_cn { "FEX 自定义" } else { "FEX custom" }.to_string());
        }

        if let Some(driver) = self
            .turnip_driver
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Turnip {driver}"));
        }

        if let Some(hdr_label) = self.hdr.as_ref().and_then(|h| h.format_label(zh_cn)) {
            parts.push(hdr_label);
        }

        if parts.is_empty() {
            return String::new();
        }

        let prefix = if zh_cn { "Armada 调优: " } else { "Armada: " };
        format!("{prefix}{}", parts.join(" · "))
    }
}

/// Parsed read-only view of `/etc/armada/game-tweaks.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArmadaGameTweaksFile {
    /// Optional global defaults (`"global"` object in `game-tweaks.json`).
    pub global: Option<ArmadaGameTweak>,
    /// Per-game tweaks keyed by Steam AppID (`"games"` map, or flat top-level map).
    pub games: BTreeMap<u32, ArmadaGameTweak>,
}

impl ArmadaGameTweaksFile {
    /// Return the raw per-game entry for `app_id` without merging global defaults.
    pub fn raw_for_app(&self, app_id: u32) -> Option<&ArmadaGameTweak> {
        self.games.get(&app_id)
    }

    /// Overlay `override_file` (e.g. `/etc/armada/game-tweaks.json`) on top of
    /// `self` (e.g. `/usr/share/armada/game-tweaks.json`).
    pub fn overlay_with(&self, override_file: &Self) -> Self {
        let global = match (&self.global, &override_file.global) {
            (Some(base), Some(over)) => Some(over.merged_over(base)),
            (None, Some(over)) => Some(over.clone()),
            (Some(base), None) => Some(base.clone()),
            (None, None) => None,
        };
        let mut games = self.games.clone();
        for (&app_id, over) in &override_file.games {
            let merged = match games.get(&app_id) {
                Some(base) => over.merged_over(base),
                None => over.clone(),
            };
            games.insert(app_id, merged);
        }
        Self { global, games }
    }

    /// Resolve the effective read-only tweak for `app_id`, merging per-game
    /// settings on top of `global` defaults when active.
    pub fn effective_for_app(&self, app_id: u32) -> Option<ArmadaGameTweak> {
        let active_global = self.global.as_ref().filter(|g| g.is_enabled());
        match (active_global, self.games.get(&app_id)) {
            (Some(global), Some(game)) if game.is_enabled() => Some(game.merged_over(global)),
            (None, Some(game)) if game.is_enabled() => Some(game.clone()),
            (Some(global), Some(_disabled_game)) => {
                global.has_any_tweak().then(|| global.clone())
            }
            (None, Some(_disabled_game)) => None,
            (Some(global), None) => global.has_any_tweak().then(|| global.clone()),
            (None, None) => None,
        }
    }

    /// Resolve the Turnip `TU_DEBUG` launch directive for `app_id`.
    ///
    /// - AppID `0` is never matched against per-game tweaks and returns `Unchanged`.
    /// - Active per-game entries take precedence over `global`.
    /// - Disabled per-game entries (`enabled: false`) fall back to `global`.
    /// - Supports `env.TU_DEBUG` (including `""` for explicit Auto and JSON `null`
    ///   for explicit unset/mask), `env.tu_debug`, `tuDebug`/`tu_debug`, and
    ///   `turnipRenderPath`/`turnip_render_path`/`turnipMode`/`turnip_mode`.
    pub fn resolve_turnip_tu_debug(&self, app_id: u32) -> TurnipTuDebugResolution {
        if app_id == 0 {
            return TurnipTuDebugResolution {
                app_id,
                source: TurnipTweakSource::None,
                directive: TurnipTuDebugDirective::Unchanged,
            };
        }
        let active_global = self.global.as_ref().filter(|g| g.is_enabled());
        let active_game = self.games.get(&app_id).filter(|g| g.is_enabled());

        let global_entry = active_global
            .map(ArmadaGameTweak::extract_tu_debug)
            .unwrap_or(EntryTuDebug::None);
        let game_entry = active_game
            .map(ArmadaGameTweak::extract_tu_debug)
            .unwrap_or(EntryTuDebug::None);

        let resolve_raw = |raw: &str| -> TurnipTuDebugDirective {
            let norm = normalize_tu_debug_tokens(raw, true);
            if norm.value.is_empty() {
                if norm.stripped_noubwc || norm.had_conflicting_selectors {
                    TurnipTuDebugDirective::Remove
                } else {
                    TurnipTuDebugDirective::ForceAuto
                }
            } else {
                TurnipTuDebugDirective::Apply {
                    value: norm.value,
                    mode: norm.mode,
                    stripped_noubwc: norm.stripped_noubwc,
                    had_conflicting_selectors: norm.had_conflicting_selectors,
                }
            }
        };

        let resolve_render_path = |mode: TurnipRenderPath, base_raw: Option<&str>| {
            let base_stripped_noubwc = base_raw
                .is_some_and(|raw| sanitize_tu_debug_for_scanout(raw).1);
            let switched = switch_tu_debug_mode(base_raw, mode, true);
            if switched.is_empty() {
                if mode == TurnipRenderPath::Auto {
                    TurnipTuDebugDirective::ForceAuto
                } else {
                    TurnipTuDebugDirective::Remove
                }
            } else {
                TurnipTuDebugDirective::Apply {
                    value: switched,
                    mode: Some(mode),
                    stripped_noubwc: base_stripped_noubwc,
                    had_conflicting_selectors: false,
                }
            }
        };

        match game_entry {
            EntryTuDebug::Masked => TurnipTuDebugResolution {
                app_id,
                source: TurnipTweakSource::PerGame,
                directive: TurnipTuDebugDirective::Remove,
            },
            EntryTuDebug::ExplicitAuto => TurnipTuDebugResolution {
                app_id,
                source: TurnipTweakSource::PerGame,
                directive: TurnipTuDebugDirective::ForceAuto,
            },
            EntryTuDebug::Value(raw) => TurnipTuDebugResolution {
                app_id,
                source: TurnipTweakSource::PerGame,
                directive: resolve_raw(&raw),
            },
            EntryTuDebug::RenderPath(mode) => {
                let global_raw = match &global_entry {
                    EntryTuDebug::Value(raw) => Some(raw.as_str()),
                    _ => None,
                };
                TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::PerGame,
                    directive: resolve_render_path(mode, global_raw),
                }
            }
            EntryTuDebug::None => match global_entry {
                EntryTuDebug::Masked => TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::Global,
                    directive: TurnipTuDebugDirective::Remove,
                },
                EntryTuDebug::ExplicitAuto => TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::Global,
                    directive: TurnipTuDebugDirective::ForceAuto,
                },
                EntryTuDebug::Value(raw) => TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::Global,
                    directive: resolve_raw(&raw),
                },
                EntryTuDebug::RenderPath(mode) => TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::Global,
                    directive: resolve_render_path(mode, None),
                },
                EntryTuDebug::None => TurnipTuDebugResolution {
                    app_id,
                    source: TurnipTweakSource::None,
                    directive: TurnipTuDebugDirective::Unchanged,
                },
            },
        }
    }
}

fn parse_armada_tweak_entry(val: &serde_json::Value) -> Result<ArmadaGameTweak, String> {
    let mut parsed: ArmadaGameTweak = serde_json::from_value(val.clone())
        .map_err(|e| format!("{e}"))?;
    if let Some(env_obj) = val.get("env").and_then(serde_json::Value::as_object) {
        for (k, v) in env_obj {
            if v.is_null() {
                parsed.env_masked.insert(k.clone());
            }
        }
    }
    Ok(parsed)
}

/// Parse `/etc/armada/game-tweaks.json` content without touching the filesystem.
///
/// Supports Armada's structured `{ "global": {...}, "games": { "<appid>": {...} } }`
/// layout, `"apps"` alias, and a flat `{ "<appid>": {...} }` map, tolerating unknown fields.
pub fn parse_game_tweaks_str(input: &str) -> Result<ArmadaGameTweaksFile, String> {
    let root: serde_json::Value =
        serde_json::from_str(input).map_err(|e| format!("invalid game-tweaks.json: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "game-tweaks.json root must be a JSON object".to_string())?;

    let mut out = ArmadaGameTweaksFile::default();

    let has_structured_keys =
        obj.contains_key("global") || obj.contains_key("games") || obj.contains_key("apps");
    if has_structured_keys {
        if let Some(global_val) = obj.get("global").filter(|v| v.is_object()) {
            let parsed = parse_armada_tweak_entry(global_val)
                .map_err(|e| format!("invalid global game-tweaks entry: {e}"))?;
            out.global = Some(parsed);
        }
        let games_map = obj
            .get("games")
            .and_then(serde_json::Value::as_object)
            .or_else(|| obj.get("apps").and_then(serde_json::Value::as_object));
        if let Some(games_obj) = games_map {
            for (key, val) in games_obj {
                let Ok(app_id) = key.trim().parse::<u32>() else {
                    continue;
                };
                if app_id == 0 || !val.is_object() {
                    continue;
                }
                let parsed = parse_armada_tweak_entry(val)
                    .map_err(|e| format!("invalid game-tweaks entry for app {app_id}: {e}"))?;
                out.games.insert(app_id, parsed);
            }
        }
    } else {
        for (key, val) in obj {
            let Ok(app_id) = key.trim().parse::<u32>() else {
                continue;
            };
            if app_id == 0 || !val.is_object() {
                continue;
            }
            let parsed = parse_armada_tweak_entry(val)
                .map_err(|e| format!("invalid game-tweaks entry for app {app_id}: {e}"))?;
            out.games.insert(app_id, parsed);
        }
    }

    Ok(out)
}

/// Read a regular, non-symlink, size-bounded UTF-8 file strictly read-only.
fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    use std::io::Read as _;

    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        match std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(path)
        {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("failed to open {}: {err}", path.display())),
        }
    };
    #[cfg(not(unix))]
    let file = {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("failed to stat {}: {err}", path.display())),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(format!("refusing non-regular tweaks file {}", path.display()));
        }
        match std::fs::File::open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("failed to open {}: {err}", path.display())),
        }
    };

    let meta = file
        .metadata()
        .map_err(|err| format!("failed to stat {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("refusing non-regular tweaks file {}", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "tweaks file {} exceeds {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "tweaks file {} exceeds {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|err| format!("invalid UTF-8 in {}: {err}", path.display()))
}

/// Read and parse an Armada `game-tweaks.json` file strictly read-only.
///
/// Refuses symlinks, special files, and oversized files (`> 512 KiB`).
/// Returns `Ok(None)` when the file does not exist.
pub fn read_game_tweaks_file(path: &Path) -> Result<Option<ArmadaGameTweaksFile>, String> {
    match read_bounded_regular_file(path, MAX_GAME_TWEAKS_BYTES)? {
        Some(content) => parse_game_tweaks_str(&content).map(Some),
        None => Ok(None),
    }
}

/// Read `/etc/armada/game-tweaks.json` strictly read-only.
pub fn read_default_game_tweaks() -> Result<Option<ArmadaGameTweaksFile>, String> {
    read_game_tweaks_file(Path::new(DEFAULT_GAME_TWEAKS_PATH))
}

/// Read factory defaults (`factory_path`) overlaid with user overrides
/// (`override_path`), strictly read-only.
pub fn read_game_tweaks_layered(
    factory_path: &Path,
    override_path: &Path,
) -> Result<Option<ArmadaGameTweaksFile>, String> {
    let factory = read_game_tweaks_file(factory_path)?;
    let custom = read_game_tweaks_file(override_path)?;
    Ok(match (factory, custom) {
        (Some(base), Some(over)) => Some(base.overlay_with(&over)),
        (None, Some(over)) => Some(over),
        (Some(base), None) => Some(base),
        (None, None) => None,
    })
}

/// Read `/usr/share/armada/game-tweaks.json` overlaid with
/// `/etc/armada/game-tweaks.json`, strictly read-only.
pub fn read_default_game_tweaks_layered() -> Result<Option<ArmadaGameTweaksFile>, String> {
    read_game_tweaks_layered(
        Path::new(DEFAULT_FACTORY_GAME_TWEAKS_PATH),
        Path::new(DEFAULT_GAME_TWEAKS_PATH),
    )
}

/// Apply resolved Turnip `TU_DEBUG` tweaks onto a launch [`Command`].
///
/// Precedence and safety guarantees:
/// 1. Explicit `cmd.env_remove("TU_DEBUG")` or explicit `cmd.env("TU_DEBUG", "")`
///    on `cmd` is authoritative and never overwritten.
/// 2. Explicit `cmd.env("TU_DEBUG", val)` containing `sysmem` or `gmem` wins over
///    `game-tweaks.json` (and explicit user `noubwc` is never silently stripped).
/// 3. Explicit `cmd.env("TU_DEBUG", val)` with ONLY non-selector tokens (e.g.
///    `perf,nobin`) is merged cleanly with the tweak's `sysmem`/`gmem` selector
///    without losing or duplicating flags.
/// 4. When `cmd` does not set `TU_DEBUG`, tweaks merge cleanly over
///    `inherited_tu_debug` (stripping `noubwc` and replacing any opposing
///    inherited selector when switching `sysmem` <-> `gmem`).
pub fn apply_turnip_tu_debug_to_command(
    cmd: &mut Command,
    app_id: u32,
    tweaks: Option<&ArmadaGameTweaksFile>,
    inherited_tu_debug: Option<&str>,
) -> TurnipTuDebugResolution {
    let resolution = match tweaks {
        Some(file) => file.resolve_turnip_tu_debug(app_id),
        None => TurnipTuDebugResolution {
            app_id,
            source: TurnipTweakSource::None,
            directive: TurnipTuDebugDirective::Unchanged,
        },
    };

    let existing_cmd_env = cmd
        .get_envs()
        .find(|(k, _)| *k == OsStr::new(ENV_TU_DEBUG))
        .map(|(_, v)| v.map(OsStr::to_os_string));

    match existing_cmd_env {
        // Explicit removal on the child command always wins.
        Some(None) => return resolution,
        // Explicit value already present on the child command.
        Some(Some(existing_os)) => {
            let Some(existing) = existing_os.to_str() else {
                return resolution;
            };
            // Explicit empty string (`TU_DEBUG=`) or explicit selector wins verbatim.
            if existing.trim().is_empty() || tu_debug_has_render_selector(existing) {
                return resolution;
            }
            // Non-selector user/plugin flags (e.g. `perf,nobin`): merge tweak flags/selector cleanly.
            if let TurnipTuDebugDirective::Apply { value, .. } = &resolution.directive {
                let merged = merge_tu_debug_values(Some(existing), value, true, false);
                if !merged.is_empty() {
                    cmd.env(ENV_TU_DEBUG, merged);
                }
            }
            return resolution;
        }
        None => {}
    }

    match &resolution.directive {
        TurnipTuDebugDirective::Remove => {
            cmd.env_remove(ENV_TU_DEBUG);
        }
        TurnipTuDebugDirective::ForceAuto => {
            if let Some(inherited) = inherited_tu_debug {
                let cleaned = switch_tu_debug_mode(Some(inherited), TurnipRenderPath::Auto, true);
                if cleaned.is_empty() {
                    cmd.env_remove(ENV_TU_DEBUG);
                } else {
                    cmd.env(ENV_TU_DEBUG, cleaned);
                }
            } else {
                cmd.env_remove(ENV_TU_DEBUG);
            }
        }
        TurnipTuDebugDirective::Apply { value, .. } => {
            let merged = merge_tu_debug_values(inherited_tu_debug, value, true, true);
            if merged.is_empty() {
                cmd.env_remove(ENV_TU_DEBUG);
            } else {
                cmd.env(ENV_TU_DEBUG, merged);
            }
        }
        TurnipTuDebugDirective::Unchanged => {
            if let Some(inherited) = inherited_tu_debug {
                let (sanitized, stripped) = sanitize_tu_debug_for_scanout(inherited);
                if stripped {
                    if sanitized.is_empty() {
                        cmd.env_remove(ENV_TU_DEBUG);
                    } else {
                        cmd.env(ENV_TU_DEBUG, sanitized);
                    }
                }
            }
        }
    }

    resolution
}

/// Apply resolved Turnip `TU_DEBUG` tweaks onto a launch environment map
/// (`BTreeMap<String, String>`), matching [`apply_turnip_tu_debug_to_command`].
pub fn apply_turnip_tu_debug_to_env_map(
    env: &mut BTreeMap<String, String>,
    app_id: u32,
    tweaks: Option<&ArmadaGameTweaksFile>,
    inherited_tu_debug: Option<&str>,
) -> TurnipTuDebugResolution {
    let resolution = match tweaks {
        Some(file) => file.resolve_turnip_tu_debug(app_id),
        None => TurnipTuDebugResolution {
            app_id,
            source: TurnipTweakSource::None,
            directive: TurnipTuDebugDirective::Unchanged,
        },
    };

    if let Some(existing) = env.get(ENV_TU_DEBUG).cloned() {
        if existing.trim().is_empty() || tu_debug_has_render_selector(&existing) {
            return resolution;
        }
        if let TurnipTuDebugDirective::Apply { value, .. } = &resolution.directive {
            let merged = merge_tu_debug_values(Some(&existing), value, true, false);
            if !merged.is_empty() {
                env.insert(ENV_TU_DEBUG.to_string(), merged);
            }
        }
        return resolution;
    }

    match &resolution.directive {
        TurnipTuDebugDirective::Remove => {
            env.remove(ENV_TU_DEBUG);
        }
        TurnipTuDebugDirective::ForceAuto => {
            if let Some(inherited) = inherited_tu_debug {
                let cleaned = switch_tu_debug_mode(Some(inherited), TurnipRenderPath::Auto, true);
                if cleaned.is_empty() {
                    env.remove(ENV_TU_DEBUG);
                } else {
                    env.insert(ENV_TU_DEBUG.to_string(), cleaned);
                }
            } else {
                env.remove(ENV_TU_DEBUG);
            }
        }
        TurnipTuDebugDirective::Apply { value, .. } => {
            let merged = merge_tu_debug_values(inherited_tu_debug, value, true, true);
            if merged.is_empty() {
                env.remove(ENV_TU_DEBUG);
            } else {
                env.insert(ENV_TU_DEBUG.to_string(), merged);
            }
        }
        TurnipTuDebugDirective::Unchanged => {
            if let Some(inherited) = inherited_tu_debug {
                let (sanitized, stripped) = sanitize_tu_debug_for_scanout(inherited);
                if stripped {
                    if sanitized.is_empty() {
                        env.remove(ENV_TU_DEBUG);
                    } else {
                        env.insert(ENV_TU_DEBUG.to_string(), sanitized);
                    }
                }
            }
        }
    }

    resolution
}

/// Read default layered Armada tweaks (`/usr/share/armada/game-tweaks.json`
/// overlaid with `/etc/armada/game-tweaks.json`) and apply Turnip `TU_DEBUG`
/// onto `cmd`. Invalid tweak files log a warning and leave `cmd` unchanged.
pub fn apply_default_turnip_tu_debug_to_command(cmd: &mut Command, app_id: u32) {
    if app_id == 0 {
        return;
    }
    let tweaks = match read_default_game_tweaks_layered() {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(app_id, error = %err, "armada game-tweaks.json invalid; preserving launch TU_DEBUG");
            return;
        }
    };
    let inherited = std::env::var(ENV_TU_DEBUG).ok();
    apply_turnip_tu_debug_to_command(cmd, app_id, tweaks.as_ref(), inherited.as_deref());
}

/// Read-only representation of `/run/armada/perf-state.json` (live applied perf state).
///
/// Tolerates unknown fields for forward compatibility across Armada releases.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmadaPerfState {
    /// Active game's Steam AppID as decimal digits, if a game is tracked.
    #[serde(
        default,
        alias = "appId",
        alias = "app_id",
        deserialize_with = "deserialize_opt_string_or_u64"
    )]
    pub appid: Option<String>,
    /// Tracked game process PID (from `SO_PEERCRED`).
    #[serde(default)]
    pub pid: Option<u32>,
    /// Whether per-game perf state is currently applied.
    #[serde(default)]
    pub active: Option<bool>,
    /// Applied CPU affinity core list for the game.
    #[serde(default, deserialize_with = "deserialize_opt_cpulist")]
    pub cores: Option<String>,
    /// Applied CPU affinity core list for Gamescope.
    #[serde(
        default,
        rename = "gamescopeCores",
        alias = "gamescope_cores",
        deserialize_with = "deserialize_opt_cpulist"
    )]
    pub gamescope_cores: Option<String>,
    /// Applied process nice value.
    #[serde(default)]
    pub nice: Option<i32>,
    /// Applied Gamescope process nice value.
    #[serde(default, rename = "gamescopeNice", alias = "gamescope_nice")]
    pub gamescope_nice: Option<i32>,
    /// Applied CPU scheduler (e.g. `"lavd"`, `"eevdf"`).
    #[serde(default)]
    pub scheduler: Option<String>,
    /// Applied FEX profile name.
    #[serde(default, rename = "fexProfile", alias = "fex_profile")]
    pub fex_profile: Option<String>,
    /// Applied Turnip driver identifier.
    #[serde(default, rename = "turnipDriver", alias = "turnip_driver")]
    pub turnip_driver: Option<String>,
    /// Applied HDR setting.
    #[serde(default, alias = "autoHdr", alias = "auto_hdr")]
    pub hdr: Option<ArmadaHdrSetting>,
    /// Applied power profile name (e.g. `"Eco"`, `"Balanced"`, `"Performance"`).
    #[serde(default, rename = "powerProfile", alias = "power_profile")]
    pub power_profile: Option<String>,
    /// Active per-game override state in real Odin 3 nested `/run/armada/perf-state.json`.
    #[serde(default, rename = "override")]
    pub override_state: Option<Box<ArmadaPerfState>>,
    /// Global baseline state in real Odin 3 nested `/run/armada/perf-state.json`.
    #[serde(default)]
    pub global: Option<Box<ArmadaPerfState>>,
}

impl ArmadaPerfState {
    /// Return the active per-game override state from nested Odin 3 JSON
    /// (`"override"`), or `self` when legacy flat top-level per-game fields
    /// (`appid` or `pid`) are populated.
    pub fn effective_override(&self) -> Option<&ArmadaPerfState> {
        if let Some(ov) = self.override_state.as_deref() {
            Some(ov)
        } else if self.appid.is_some() || self.pid.is_some() {
            Some(self)
        } else {
            None
        }
    }

    /// Parse the active game's numeric Steam AppID if present and valid,
    /// supporting both nested Odin 3 `override.appid` and legacy flat `appid`.
    pub fn app_id_u32(&self) -> Option<u32> {
        let raw = self
            .override_state
            .as_deref()
            .and_then(|ov| ov.appid.as_deref())
            .or(self.appid.as_deref())?;
        raw.trim().parse::<u32>().ok()
    }
}

/// Parse `/run/armada/perf-state.json` content without touching the filesystem.
pub fn parse_perf_state_str(input: &str) -> Result<ArmadaPerfState, String> {
    serde_json::from_str::<ArmadaPerfState>(input)
        .map_err(|e| format!("invalid perf-state.json: {e}"))
}

/// Read and parse an Armada `perf-state.json` file strictly read-only.
///
/// Returns `Ok(None)` when the file does not exist.
pub fn read_perf_state_file(path: &Path) -> Result<Option<ArmadaPerfState>, String> {
    match std::fs::read_to_string(path) {
        Ok(content) => parse_perf_state_str(&content).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("failed to read {}: {err}", path.display())),
    }
}

/// Read `/run/armada/perf-state.json` strictly read-only.
pub fn read_default_perf_state() -> Result<Option<ArmadaPerfState>, String> {
    read_perf_state_file(Path::new(DEFAULT_PERF_STATE_PATH))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_message_wire_format_game_launched_uses_decimal_string_appid() {
        let msg = SessionSocketMessage::GameLaunched { app_id: 1245620 };
        let line = msg.to_json_line();
        assert_eq!(line, "{\"action\":\"game_launched\",\"appid\":\"1245620\"}\n");

        let parsed: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed["action"], "game_launched");
        assert_eq!(parsed["appid"], serde_json::Value::String("1245620".into()));
        assert!(parsed["appid"].is_string());
    }

    #[test]
    fn session_message_wire_format_reapply_perf() {
        let msg = SessionSocketMessage::ReapplyPerf;
        let line = msg.to_json_line();
        assert_eq!(line, "{\"action\":\"reapply_perf\"}\n");

        let parsed: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed["action"], "reapply_perf");
        assert!(parsed.get("appid").is_none());
    }

    #[test]
    fn timeout_is_strictly_bounded() {
        assert_eq!(bounded_timeout(Duration::ZERO), Duration::from_millis(1));
        assert_eq!(
            bounded_timeout(Duration::from_millis(50)),
            Duration::from_millis(50)
        );
        assert_eq!(bounded_timeout(Duration::from_secs(10)), MAX_NOTIFY_TIMEOUT);
    }

    #[test]
    fn missing_socket_returns_graceful_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist-session.sock");
        let outcome = notify_armada_session_unix(
            &missing,
            &SessionSocketMessage::GameLaunched { app_id: 570 },
            Duration::from_millis(100),
        );
        #[cfg(unix)]
        assert_eq!(outcome, NotifyOutcome::SocketAbsent);
        #[cfg(not(unix))]
        assert_eq!(outcome, NotifyOutcome::UnsupportedPlatform);
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_round_trip_delivers_exact_newline_delimited_json() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("session.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = std::thread::spawn(move || {
            let mut received = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                received.push(line);
            }
            received
        });

        let out1 = notify_armada_session_unix(
            &sock_path,
            &SessionSocketMessage::GameLaunched { app_id: 2358720 },
            Duration::from_millis(200),
        );
        let out2 = notify_armada_session_unix(
            &sock_path,
            &SessionSocketMessage::ReapplyPerf,
            Duration::from_millis(200),
        );

        assert_eq!(out1, NotifyOutcome::Delivered);
        assert_eq!(out2, NotifyOutcome::Delivered);
        assert!(out1.is_delivered());

        let received = server.join().unwrap();
        assert_eq!(
            received,
            vec![
                "{\"action\":\"game_launched\",\"appid\":\"2358720\"}\n".to_string(),
                "{\"action\":\"reapply_perf\"}\n".to_string(),
            ]
        );
    }

    #[test]
    fn parse_structured_game_tweaks_and_tolerate_unknown_fields() {
        let json = r#"{
            "schemaVersion": 2,
            "global": {
                "cores": "2-7",
                "gamescopeCores": "0-1",
                "nice": -5,
                "fexProfile": "default",
                "hdr": "auto",
                "autoApplyCompat": true,
                "futureUnknownKnob": { "nested": [1, 2, 3] }
            },
            "games": {
                "1245620": {
                    "cores": "4-7",
                    "nice": -10,
                    "fexProfile": "performance",
                    "fexConfig": { "TSOEnabled": "1", "X87ReducedPrecision": "1" },
                    "turnipDriver": "user:turnip-25.2",
                    "hdr": "game",
                    "env": { "DXVK_HUD": "fps" }
                },
                "999999": {
                    "enabled": false,
                    "cores": "0-3"
                },
                "not-a-number": {
                    "cores": "0-1"
                }
            }
        }"#;

        let parsed = parse_game_tweaks_str(json).unwrap();
        let raw = parsed.raw_for_app(1245620).unwrap();
        assert_eq!(raw.cores.as_deref(), Some("4-7"));
        assert_eq!(raw.gamescope_cores, None);
        assert_eq!(raw.nice, Some(-10));
        assert_eq!(raw.fex_profile.as_deref(), Some("performance"));
        assert_eq!(raw.turnip_driver.as_deref(), Some("user:turnip-25.2"));
        assert_eq!(raw.hdr, Some(ArmadaHdrSetting::Mode("game".to_string())));

        // Effective merge inherits gamescopeCores from global while overriding cores/nice/hdr.
        let eff = parsed.effective_for_app(1245620).unwrap();
        assert_eq!(eff.cores.as_deref(), Some("4-7"));
        assert_eq!(eff.gamescope_cores.as_deref(), Some("0-1"));
        assert_eq!(eff.nice, Some(-10));
        assert_eq!(eff.fex_profile.as_deref(), Some("performance"));
        assert_eq!(eff.turnip_driver.as_deref(), Some("user:turnip-25.2"));
        assert_eq!(eff.hdr, Some(ArmadaHdrSetting::Mode("game".to_string())));

        // Disabled per-game tweak falls back to global defaults when global has tweaks.
        let disabled_eff = parsed.effective_for_app(999999).unwrap();
        assert_eq!(disabled_eff.cores.as_deref(), Some("2-7"));
    }

    #[test]
    fn parse_flat_game_tweaks_with_array_cores_and_bool_hdr() {
        let json = r#"{
            "413150": {
                "cores": [4, 5, 6, 7],
                "gamescope_cores": [0, 1],
                "hdr": true,
                "unknownField": "ignored"
            }
        }"#;

        let parsed = parse_game_tweaks_str(json).unwrap();
        let entry = parsed.effective_for_app(413150).unwrap();
        assert_eq!(entry.cores.as_deref(), Some("4,5,6,7"));
        assert_eq!(entry.gamescope_cores.as_deref(), Some("0,1"));
        assert_eq!(entry.hdr, Some(ArmadaHdrSetting::Bool(true)));
    }

    #[test]
    fn read_game_tweaks_and_perf_state_missing_files_return_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            read_game_tweaks_file(&tmp.path().join("missing-tweaks.json")).unwrap(),
            None
        );
        assert_eq!(
            read_perf_state_file(&tmp.path().join("missing-perf.json")).unwrap(),
            None
        );
    }

    #[test]
    fn parse_perf_state_tolerates_unknown_fields_and_numeric_appid() {
        let json = r#"{
            "appid": 1245620,
            "pid": 4242,
            "active": true,
            "cores": "4-7",
            "gamescopeCores": "0-1",
            "nice": -5,
            "scheduler": "lavd",
            "fexProfile": "performance",
            "turnipDriver": "builtin:turnip-25",
            "hdr": "auto",
            "powerProfile": "Performance",
            "extraTelemetry": { "tempC": 58.2 }
        }"#;

        let state = parse_perf_state_str(json).unwrap();
        assert_eq!(state.appid.as_deref(), Some("1245620"));
        assert_eq!(state.app_id_u32(), Some(1245620));
        assert_eq!(state.pid, Some(4242));
        assert_eq!(state.active, Some(true));
        assert_eq!(state.cores.as_deref(), Some("4-7"));
        assert_eq!(state.gamescope_cores.as_deref(), Some("0-1"));
        assert_eq!(state.nice, Some(-5));
        assert_eq!(state.scheduler.as_deref(), Some("lavd"));
        assert_eq!(state.fex_profile.as_deref(), Some("performance"));
        assert_eq!(state.turnip_driver.as_deref(), Some("builtin:turnip-25"));
        assert_eq!(state.hdr, Some(ArmadaHdrSetting::Mode("auto".to_string())));
        assert_eq!(state.power_profile.as_deref(), Some("Performance"));
    }

    #[test]
    fn format_tweak_badge_zh_cn_and_en() {
        let tweak = ArmadaGameTweak {
            enabled: Some(true),
            cores: Some("4-7".to_string()),
            gamescope_cores: Some("0-1".to_string()),
            nice: Some(-10),
            fex_profile: Some("performance".to_string()),
            turnip_driver: Some("user:turnip-25".to_string()),
            hdr: Some(ArmadaHdrSetting::Mode("auto".to_string())),
            ..ArmadaGameTweak::default()
        };

        assert_eq!(
            tweak.format_tweak_badge(true),
            "Armada 调优: 核心 4-7 · Gamescope 0-1 · Nice -10 · FEX performance · Turnip user:turnip-25 · 自动 HDR"
        );
        assert_eq!(
            tweak.format_tweak_badge(false),
            "Armada: CPU 4-7 · GS 0-1 · Nice -10 · FEX performance · Turnip user:turnip-25 · Auto HDR"
        );

        let empty = ArmadaGameTweak::default();
        assert_eq!(empty.format_tweak_badge(true), "");
        assert_eq!(empty.format_tweak_badge(false), "");

        let disabled = ArmadaGameTweak {
            enabled: Some(false),
            cores: Some("0-3".to_string()),
            ..ArmadaGameTweak::default()
        };
        assert_eq!(disabled.format_tweak_badge(true), "Armada 调优已禁用");
        assert_eq!(disabled.format_tweak_badge(false), "Armada tweaks disabled");
    }

    #[test]
    fn parse_perf_state_real_odin3_nested_json_and_cleared_override() {
        let active_json = r#"{"global":{"gamescopeCores":[0],"gamescopeNice":-20},"override":{"appid":"70300","autoHdr":true,"gamescopeCores":[0],"gamescopeNice":-20,"pid":385305}}"#;
        let state = parse_perf_state_str(active_json).unwrap();
        assert_eq!(state.app_id_u32(), Some(70300));
        let global = state.global.as_deref().expect("global block");
        assert_eq!(global.gamescope_cores.as_deref(), Some("0"));
        assert_eq!(global.gamescope_nice, Some(-20));
        let ov = state.effective_override().expect("active override block");
        assert_eq!(ov.appid.as_deref(), Some("70300"));
        assert_eq!(ov.app_id_u32(), Some(70300));
        assert_eq!(ov.pid, Some(385305));
        assert_eq!(ov.hdr, Some(ArmadaHdrSetting::Bool(true)));
        assert_eq!(ov.gamescope_cores.as_deref(), Some("0"));
        assert_eq!(ov.gamescope_nice, Some(-20));

        // After game exit, Armada drops `"override"` while keeping `"global"`.
        let cleared_json = r#"{"global":{"gamescopeCores":[0],"gamescopeNice":-20}}"#;
        let cleared = parse_perf_state_str(cleared_json).unwrap();
        assert!(cleared.override_state.is_none());
        assert!(cleared.effective_override().is_none());
        assert_eq!(cleared.app_id_u32(), None);
        assert_eq!(
            cleared.global.as_deref().and_then(|g| g.gamescope_nice),
            Some(-20)
        );

        // Legacy flat JSON still resolves through `effective_override()`.
        let flat = parse_perf_state_str(r#"{"appid":"553420","pid":9001}"#).unwrap();
        assert_eq!(flat.app_id_u32(), Some(553420));
        assert_eq!(flat.effective_override().and_then(|s| s.pid), Some(9001));
    }

    #[cfg(unix)]
    #[test]
    fn pre_exec_notify_rejects_zero_appid_and_overlong_path() {
        assert!(PreparedGameLaunchNotify::new(Path::new("/tmp/a.sock"), 0).is_none());
        assert!(PreparedGameLaunchNotify::new(Path::new(""), 70300).is_none());
        let overlong = format!("/tmp/{}.sock", "a".repeat(200));
        assert!(PreparedGameLaunchNotify::new(Path::new(&overlong), 70300).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn pre_exec_notify_missing_socket_fails_silently_under_5ms() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        use std::time::Instant;

        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing-armada-session.sock");
        let prepared = PreparedGameLaunchNotify::new(&missing, 70300).unwrap();

        let started = Instant::now();
        // SAFETY: async-signal-safe syscalls on a valid pre-built struct.
        unsafe {
            prepared.send_pre_exec();
        }
        let direct_elapsed = started.elapsed();
        assert!(
            direct_elapsed < Duration::from_millis(5),
            "missing socket should fail immediately with ENOENT, took {direct_elapsed:?}"
        );

        let true_bin = if Path::new("/bin/true").exists() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        };
        let mut cmd = Command::new(true_bin);
        // SAFETY: `send_pre_exec` invokes only async-signal-safe libc syscalls.
        unsafe {
            cmd.pre_exec(move || {
                prepared.send_pre_exec();
                Ok(())
            });
        }
        assert!(cmd.status().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pre_exec_notify_delivers_child_pid_via_so_peercred() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::io::AsRawFd;
        use std::os::unix::net::UnixListener;
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("session.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut cred = libc::ucred {
                pid: 0,
                uid: 0,
                gid: 0,
            };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            // SAFETY: valid socket fd and properly sized `libc::ucred` buffer.
            let rc = unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
                    &mut len,
                )
            };
            assert_eq!(rc, 0, "getsockopt(SO_PEERCRED) failed");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let _ = stream.write_all(b"{\"ok\":true}\n");
            (cred.pid as u32, line)
        });

        let prepared = PreparedGameLaunchNotify::new(&sock_path, 70300).unwrap();
        let true_bin = if Path::new("/bin/true").exists() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        };
        let mut cmd = Command::new(true_bin);
        // SAFETY: `send_pre_exec` invokes only async-signal-safe libc syscalls.
        unsafe {
            cmd.pre_exec(move || {
                prepared.send_pre_exec();
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        let child_pid = child.id();
        assert!(child.wait().unwrap().success());

        let (peer_pid, line) = server.join().unwrap();
        assert_eq!(peer_pid, child_pid);
        assert_ne!(peer_pid, std::process::id());
        assert_eq!(line, "{\"action\":\"game_launched\",\"appid\":\"70300\"}\n");
    }

    fn cmd_env_state(cmd: &Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, v)| v.map(|val| val.to_string_lossy().into_owned()))
    }

    #[test]
    fn turnip_tu_debug_resolves_json_schema_and_key_variants() {
        // 1. Standard Armada Control structured layout (global + games + env.TU_DEBUG).
        let structured = parse_game_tweaks_str(
            r#"{
                "global": { "env": { "TU_DEBUG": "sysmem" } },
                "games": {
                    " 553420 ": { "env": { "TU_DEBUG": "GMEM" } },
                    "70300": { "env": { "tu_debug": "perf, SYSMEM" } },
                    "100": { "turnipRenderPath": "gmem" },
                    "101": { "turnip_render_path": "sysmem" },
                    "102": { "turnipMode": "SYSMEM" },
                    "103": { "turnip_mode": "auto" },
                    "104": { "tuDebug": "nobin,gmem" },
                    "105": { "tu_debug": "perf", "turnipRenderPath": "sysmem" },
                    "106": { "env": { "TU_DEBUG": "perf" }, "turnipRenderPath": "gmem" }
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            structured.resolve_turnip_tu_debug(0),
            TurnipTuDebugResolution {
                app_id: 0,
                source: TurnipTweakSource::None,
                directive: TurnipTuDebugDirective::Unchanged,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(553420),
            TurnipTuDebugResolution {
                app_id: 553420,
                source: TurnipTweakSource::PerGame,
                directive: TurnipTuDebugDirective::Apply {
                    value: "gmem".into(),
                    mode: Some(TurnipRenderPath::Gmem),
                    stripped_noubwc: false,
                    had_conflicting_selectors: false,
                },
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(70300).directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(100).directive,
            TurnipTuDebugDirective::Apply {
                value: "gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(101).directive,
            TurnipTuDebugDirective::Apply {
                value: "sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(102).directive,
            TurnipTuDebugDirective::Apply {
                value: "sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(103).directive,
            TurnipTuDebugDirective::ForceAuto
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(104).directive,
            TurnipTuDebugDirective::Apply {
                value: "nobin,gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(105).directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            structured.resolve_turnip_tu_debug(106).directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // 2. "apps" alias without "global".
        let apps_alias = parse_game_tweaks_str(
            r#"{ "apps": { "553420": { "turnip_mode": "sysmem" } } }"#,
        )
        .unwrap();
        assert_eq!(
            apps_alias.resolve_turnip_tu_debug(553420).directive,
            TurnipTuDebugDirective::Apply {
                value: "sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // 3. Flat per-AppID JSON map.
        let flat = parse_game_tweaks_str(
            r#"{ "553420": { "env": { "TU_DEBUG": "sysmem" } }, "70300": { "tu_debug": "gmem" } }"#,
        )
        .unwrap();
        assert_eq!(
            flat.resolve_turnip_tu_debug(553420).directive,
            TurnipTuDebugDirective::Apply {
                value: "sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        assert_eq!(
            flat.resolve_turnip_tu_debug(70300).directive,
            TurnipTuDebugDirective::Apply {
                value: "gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // 4. Malformed TU_DEBUG types and control characters fail closed.
        assert!(parse_game_tweaks_str(r#"{"games":{"553420":{"env":{"TU_DEBUG":12}}}}"#).is_err());
        assert!(parse_game_tweaks_str(r#"{"games":{"553420":{"env":["sysmem"]}}}"#).is_err());
        assert!(parse_game_tweaks_str(r#"{"games":{"553420":{"env":{"TU_DEBUG":"sysmem\nBAD"}}}}"#).is_err());
        assert!(parse_game_tweaks_str(r#"{"games":{"553420":{"tuDebug":"sysmem\u0000"}}}"#).is_err());
    }

    #[test]
    fn turnip_tu_debug_per_appid_vs_global_disabled_masked_and_force_auto() {
        let tweaks = parse_game_tweaks_str(
            r#"{
                "global": { "env": { "TU_DEBUG": "perf,sysmem" } },
                "games": {
                    "553420": { "env": { "TU_DEBUG": "gmem" } },
                    "553421": { "enabled": false, "env": { "TU_DEBUG": "gmem" } },
                    "553422": { "env": { "TU_DEBUG": "" } },
                    "553423": { "env": { "TU_DEBUG": null } },
                    "553424": { "turnipRenderPath": "gmem" }
                }
            }"#,
        )
        .unwrap();

        // Unlisted app inherits global.
        let inherited = tweaks.resolve_turnip_tu_debug(99999);
        assert_eq!(inherited.source, TurnipTweakSource::Global);
        assert_eq!(
            inherited.directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // Per-game overrides global.
        let own = tweaks.resolve_turnip_tu_debug(553420);
        assert_eq!(own.source, TurnipTweakSource::PerGame);
        assert_eq!(
            own.directive,
            TurnipTuDebugDirective::Apply {
                value: "gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // Disabled per-game falls back to global.
        let disabled = tweaks.resolve_turnip_tu_debug(553421);
        assert_eq!(disabled.source, TurnipTweakSource::Global);
        assert_eq!(disabled.directive, inherited.directive);

        // Explicit "" forces Auto, stripping inherited/global sysmem while keeping unrelated flags.
        let mut cmd_auto = Command::new("game");
        let res_auto = apply_turnip_tu_debug_to_command(
            &mut cmd_auto,
            553422,
            Some(&tweaks),
            Some("nobin,sysmem,noubwc"),
        );
        assert_eq!(res_auto.source, TurnipTweakSource::PerGame);
        assert_eq!(res_auto.directive, TurnipTuDebugDirective::ForceAuto);
        assert_eq!(cmd_env_state(&cmd_auto, ENV_TU_DEBUG), Some(Some("nobin".into())));

        // Explicit null masks global TU_DEBUG and calls env_remove.
        let mut cmd_mask = Command::new("game");
        let res_mask = apply_turnip_tu_debug_to_command(
            &mut cmd_mask,
            553423,
            Some(&tweaks),
            Some("sysmem"),
        );
        assert_eq!(res_mask.source, TurnipTweakSource::PerGame);
        assert_eq!(res_mask.directive, TurnipTuDebugDirective::Remove);
        assert_eq!(cmd_env_state(&cmd_mask, ENV_TU_DEBUG), Some(None));

        // Per-game turnipRenderPath switches global selector cleanly without losing global perf flag.
        let switched = tweaks.resolve_turnip_tu_debug(553424);
        assert_eq!(switched.source, TurnipTweakSource::PerGame);
        assert_eq!(
            switched.directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // Disabled global stops global fallback.
        let disabled_global = parse_game_tweaks_str(
            r#"{ "global": { "enabled": false, "env": { "TU_DEBUG": "sysmem" } }, "games": {} }"#,
        )
        .unwrap();
        assert_eq!(
            disabled_global.resolve_turnip_tu_debug(99999).directive,
            TurnipTuDebugDirective::Unchanged
        );
    }

    #[test]
    fn turnip_tu_debug_layered_factory_and_override_files_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let factory = tmp.path().join("factory-game-tweaks.json");
        let custom = tmp.path().join("etc-game-tweaks.json");

        assert_eq!(read_game_tweaks_layered(&factory, &custom).unwrap(), None);

        std::fs::write(
            &factory,
            r#"{
                "global": { "env": { "TU_DEBUG": "perf,sysmem" } },
                "games": {
                    "553420": { "env": { "TU_DEBUG": "sysmem" } },
                    "70300": { "env": { "TU_DEBUG": "gmem" } }
                }
            }"#,
        )
        .unwrap();

        let only_factory = read_game_tweaks_layered(&factory, &custom).unwrap().unwrap();
        assert_eq!(
            only_factory.resolve_turnip_tu_debug(553420).directive,
            TurnipTuDebugDirective::Apply {
                value: "sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        std::fs::write(
            &custom,
            r#"{
                "games": {
                    "553420": { "env": { "TU_DEBUG": "gmem" } },
                    "70300": { "env": { "TU_DEBUG": null } }
                }
            }"#,
        )
        .unwrap();

        let layered = read_game_tweaks_layered(&factory, &custom).unwrap().unwrap();
        // Override switches 553420 from factory sysmem -> gmem.
        assert_eq!(
            layered.resolve_turnip_tu_debug(553420).directive,
            TurnipTuDebugDirective::Apply {
                value: "gmem".into(),
                mode: Some(TurnipRenderPath::Gmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );
        // Override null masks factory 70300 TU_DEBUG.
        assert_eq!(
            layered.resolve_turnip_tu_debug(70300).directive,
            TurnipTuDebugDirective::Remove
        );
        // Unlisted app still inherits factory global.
        assert_eq!(
            layered.resolve_turnip_tu_debug(12345).directive,
            TurnipTuDebugDirective::Apply {
                value: "perf,sysmem".into(),
                mode: Some(TurnipRenderPath::Sysmem),
                stripped_noubwc: false,
                had_conflicting_selectors: false,
            }
        );

        // Oversized file (> 512 KiB) fails closed.
        let oversize = tmp.path().join("oversize.json");
        std::fs::write(&oversize, vec![b' '; (MAX_GAME_TWEAKS_BYTES + 64) as usize]).unwrap();
        assert!(read_game_tweaks_file(&oversize).is_err());

        #[cfg(unix)]
        {
            let link = tmp.path().join("link.json");
            std::os::unix::fs::symlink(&factory, &link).unwrap();
            assert!(read_game_tweaks_file(&link).is_err());
        }
    }

    #[test]
    fn turnip_tu_debug_token_merge_dedup_switch_and_noubwc_sanitization() {
        // Case-insensitive dedup + canonical lowercase selector + drop bare "auto".
        let norm = normalize_tu_debug_tokens("perf, SYSMEM , PERF  nobin,auto,sysmem,NOUBWC", true);
        assert_eq!(norm.value, "perf,nobin,sysmem");
        assert_eq!(norm.mode, Some(TurnipRenderPath::Sysmem));
        assert!(norm.stripped_noubwc);
        assert!(!norm.had_conflicting_selectors);

        // Clean switching sysmem <-> gmem <-> auto without losing unrelated flags.
        assert_eq!(
            switch_tu_debug_mode(Some("perf,sysmem,nobin"), TurnipRenderPath::Gmem, true),
            "perf,nobin,gmem"
        );
        assert_eq!(
            switch_tu_debug_mode(Some("perf,gmem,nobin"), TurnipRenderPath::Sysmem, true),
            "perf,nobin,sysmem"
        );
        assert_eq!(
            switch_tu_debug_mode(Some("perf,gmem,nobin"), TurnipRenderPath::Auto, true),
            "perf,nobin"
        );
        assert_eq!(
            switch_tu_debug_mode(Some("gmem"), TurnipRenderPath::Auto, true),
            ""
        );

        // Conflicting sysmem + gmem drops both selectors and preserves unrelated flags.
        let conflict = normalize_tu_debug_tokens("perf,sysmem,gmem", true);
        assert_eq!(conflict.value, "perf");
        assert_eq!(conflict.mode, None);
        assert!(conflict.had_conflicting_selectors);

        // Merge overlay onto base: replaces opposing selector, keeps unrelated flags without duplicates.
        assert_eq!(
            merge_tu_debug_values(Some("nobin,gmem,noubwc"), "perf,nobin,sysmem", true, true),
            "nobin,perf,sysmem"
        );
        // Merge with explicit user base keeps user's noubwc when strip_base_noubwc=false.
        assert_eq!(
            merge_tu_debug_values(Some("noubwc,perf"), "noubwc,gmem", true, false),
            "noubwc,perf,gmem"
        );
    }

    #[test]
    fn turnip_tu_debug_command_and_env_map_precedence_and_merge() {
        let tweaks = parse_game_tweaks_str(
            r#"{
                "games": {
                    "553420": { "env": { "TU_DEBUG": "noubwc,sysmem" } },
                    "553421": { "env": { "TU_DEBUG": "sysmem,gmem" } },
                    "553422": { "env": { "TU_DEBUG": "noubwc" } }
                }
            }"#,
        )
        .unwrap();

        // 1. Fresh Command gets sanitized sysmem.
        let mut fresh = Command::new("game");
        apply_turnip_tu_debug_to_command(&mut fresh, 553420, Some(&tweaks), None);
        assert_eq!(cmd_env_state(&fresh, ENV_TU_DEBUG), Some(Some("sysmem".into())));

        // 2. Inherited host TU_DEBUG=nobin,gmem,noubwc merges cleanly and switches gmem -> sysmem.
        let mut from_host = Command::new("game");
        apply_turnip_tu_debug_to_command(
            &mut from_host,
            553420,
            Some(&tweaks),
            Some("nobin,gmem,noubwc"),
        );
        assert_eq!(
            cmd_env_state(&from_host, ENV_TU_DEBUG),
            Some(Some("nobin,sysmem".into()))
        );

        // 3. Pre-existing non-selector TU_DEBUG on Command merges without losing or duplicating flags.
        let mut pre_non_selector = Command::new("game");
        pre_non_selector.env(ENV_TU_DEBUG, "perf,nobin");
        apply_turnip_tu_debug_to_command(&mut pre_non_selector, 553420, Some(&tweaks), None);
        assert_eq!(
            cmd_env_state(&pre_non_selector, ENV_TU_DEBUG),
            Some(Some("perf,nobin,sysmem".into()))
        );

        // 4. Explicit user TU_DEBUG=gmem on Command wins over tweak sysmem.
        let mut explicit_gmem = Command::new("game");
        explicit_gmem.env(ENV_TU_DEBUG, "noubwc,gmem");
        apply_turnip_tu_debug_to_command(&mut explicit_gmem, 553420, Some(&tweaks), None);
        assert_eq!(
            cmd_env_state(&explicit_gmem, ENV_TU_DEBUG),
            Some(Some("noubwc,gmem".into()))
        );

        // 5. Explicit user TU_DEBUG="" or env_remove("TU_DEBUG") wins verbatim.
        let mut explicit_empty = Command::new("game");
        explicit_empty.env(ENV_TU_DEBUG, "");
        apply_turnip_tu_debug_to_command(&mut explicit_empty, 553420, Some(&tweaks), None);
        assert_eq!(cmd_env_state(&explicit_empty, ENV_TU_DEBUG), Some(Some(String::new())));

        let mut explicit_removed = Command::new("game");
        explicit_removed.env_remove(ENV_TU_DEBUG);
        apply_turnip_tu_debug_to_command(&mut explicit_removed, 553420, Some(&tweaks), None);
        assert_eq!(cmd_env_state(&explicit_removed, ENV_TU_DEBUG), Some(None));

        // 6. Conflicting sysmem,gmem or noubwc-only tweak emits env_remove.
        for id in [553421, 553422] {
            let mut cmd = Command::new("game");
            apply_turnip_tu_debug_to_command(&mut cmd, id, Some(&tweaks), Some("gmem"));
            assert_eq!(cmd_env_state(&cmd, ENV_TU_DEBUG), Some(None));
        }

        // 7. Identical behavior on BTreeMap launch env map.
        let mut env_map = BTreeMap::from([(ENV_TU_DEBUG.to_string(), "perf,nobin".to_string())]);
        apply_turnip_tu_debug_to_env_map(&mut env_map, 553420, Some(&tweaks), None);
        assert_eq!(env_map.get(ENV_TU_DEBUG).map(String::as_str), Some("perf,nobin,sysmem"));

        let mut host_map = BTreeMap::new();
        apply_turnip_tu_debug_to_env_map(&mut host_map, 553420, Some(&tweaks), Some("gmem,perf"));
        assert_eq!(host_map.get(ENV_TU_DEBUG).map(String::as_str), Some("perf,sysmem"));
    }
}
