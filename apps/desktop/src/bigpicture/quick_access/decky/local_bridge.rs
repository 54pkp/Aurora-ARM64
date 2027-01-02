//! Host-controlled, procfs-verified loopback bridge for Decky plugins.
//!
//! Preserves the existing Wine Cellar WebSocket bridge manager while adding a
//! generalized, version- and hash-agnostic procfs-verified Loopback Service
//! Proxy for non-declared Decky plugins with a local loopback daemon (such as
//! Clash Mihomo on :9090). The Wine Cellar port is reserved for its declared
//! protocol and may never be reached through the generic proxy:
//!
//! * accepts only `http://` or `ws://` loopback targets (`127.0.0.1`,
//!   `localhost`, `[::1]`) on unprivileged ports (`>= 1024`), explicitly
//!   blocking Decky Loader's own control port (`1337`);
//! * verifies via `/proc/net/tcp` and `/proc/net/tcp6` + `/proc/<pid>/fd` +
//!   `/proc/<pid>/status` that an unambiguous same-user loopback listener owns
//!   the socket;
//! * for `LoopbackPolicy::PluginOwned`, walks the process tree up to
//!   `PluginLoader` / `Decky Loader*` and matches `DECKY_PLUGIN_DIR` /
//!   `DECKY_PLUGIN_NAME` without hardcoding plugin versions or SHA-256 hashes;
//! * reuses a shared `OnceLock<reqwest::Client>` with `no_proxy()` and
//!   `Policy::none()` redirects for HTTP loopback calls.

mod declaration;
mod manager;
mod procfs;
mod protocol;
mod wine_cellar;

/// Routing hint only: reserve declared names for the dedicated review flow.
/// Never grants a capability; the bridge still verifies version, hashes, peer and consent.
pub(super) fn is_declared_plugin(plugin: &super::inventory::Plugin) -> bool {
    declaration::candidate(plugin).is_some()
}

pub(super) use declaration::REVIEW_ID;
pub(super) use manager::{
    BridgeCommand, BridgeOutput, BridgeStatus, Prepared, prepare, start,
};

use std::collections::BTreeMap;
#[cfg(any(target_os = "linux", test))]
use std::fs;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const DECKY_LOADER_PORT: u16 = 1337;
const MIN_UNPRIVILEGED_PORT: u16 = 1024;
#[cfg(any(target_os = "linux", test))]
const MAX_TREE_DEPTH: usize = 32;

pub(super) const MAX_HTTP_STREAMS_PER_VIEW: usize = 8;
pub(super) const MAX_HTTP_CHUNK_BYTES: usize = 32 * 1024;
const MAX_ONESHOT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_REQUEST_BODY_BYTES: usize = 1024 * 1024;
const MAX_HTTP_HEADERS: usize = 64;
const MAX_HEADER_NAME_BYTES: usize = 128;
const MAX_HEADER_VALUE_BYTES: usize = 4096;
const MAX_STREAM_CHUNKS_PER_SEC: u32 = 256;
const MAX_STREAM_BYTES_PER_SEC: usize = 4 * 1024 * 1024;
const STREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_OPEN_HEADER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoopbackScheme {
    Http,
    Ws,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackTarget {
    pub scheme: LoopbackScheme,
    pub host: String,
    pub port: u16,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LoopbackPolicy {
    /// Listener must belong to a Loader-owned plugin subtree matching `plugin_name`
    /// via `DECKY_PLUGIN_NAME` or `DECKY_PLUGIN_DIR` (version- and hash-agnostic).
    PluginOwned { plugin_name: String },
    /// Listener is an explicitly user-approved local daemon (e.g. Clash Mihomo)
    /// owned by the current user on the declared loopback port.
    UserApprovedDaemon { port: u16 },
    /// Listener is a root-flagged allowlisted local daemon (strictly
    /// `Decky Clash ARM64` / `mihomo` / `clash`) verified via `/proc/net/tcp[6]`
    /// plus world-readable `/proc/<pid>/status`, `/proc/<pid>/comm`, and
    /// `/proc/<pid>/cmdline` (accepts UID 0 or current effective UID).
    AllowlistedRootDaemon { plugin_name: String, port: u16 },
}

fn is_allowlisted_root_clash_plugin(plugin_name: &str) -> bool {
    matches!(
        plugin_name.trim(),
        "Decky Clash ARM64" | "Decky Clash" | "decky-clash" | "decky-clash-arm64"
    )
}

fn loopback_policy_for_plugin(plugin_name: &str, port: u16) -> LoopbackPolicy {
    if is_allowlisted_root_clash_plugin(plugin_name) {
        LoopbackPolicy::AllowlistedRootDaemon {
            plugin_name: plugin_name.trim().to_owned(),
            port,
        }
    } else {
        LoopbackPolicy::UserApprovedDaemon { port }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VerifiedLoopbackListener {
    pub pid: u32,
    #[cfg(test)]
    pub inode: u64,
    #[cfg(test)]
    pub port: u16,
    #[cfg(test)]
    pub ipv6: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoopbackVerifyError {
    InvalidUrl,
    ForbiddenPort,
    NonLoopbackHost,
    UnreadableProcfs,
    NotListening,
    AmbiguousListener,
    WrongOwner,
    NotLoaderOwned,
    PluginMismatch,
    InvalidMethod,
    InvalidHeader,
    TooManyStreams,
    ResponseTooLarge,
    TransportError,
}

impl LoopbackVerifyError {
    /// Short redacted error code safe for logs and JS bridge replies.
    /// Never includes URLs, headers, tokens, or daemon payloads.
    pub(super) fn redacted_code(self) -> &'static str {
        match self {
            Self::InvalidUrl => "invalid_url",
            Self::ForbiddenPort => "forbidden_port",
            Self::NonLoopbackHost => "non_loopback_host",
            Self::UnreadableProcfs => "unreadable_procfs",
            Self::NotListening => "not_listening",
            Self::AmbiguousListener => "ambiguous_listener",
            Self::WrongOwner => "wrong_owner",
            Self::NotLoaderOwned => "not_loader_owned",
            Self::PluginMismatch => "plugin_mismatch",
            Self::InvalidMethod => "invalid_method",
            Self::InvalidHeader => "invalid_header",
            Self::TooManyStreams => "too_many_streams",
            Self::ResponseTooLarge => "response_too_large",
            Self::TransportError => "transport_error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackHttpRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackHttpResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Internal stream instance, scoped by the host's plugin view and its
/// application/account context generation. The JS bridge still uses stream_id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HttpStreamKey {
    pub stream_id: u64,
    instance: u64,
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LoopbackStreamEvent {
    Chunk { key: HttpStreamKey, data: String },
    Closed { key: HttpStreamKey, error: Option<String> },
    // An open rejected before its headers must still retire the slot. This
    // is internal housekeeping, not a JS stream-close notification.
    OpenFailed { key: HttpStreamKey },
}

impl LoopbackStreamEvent {
    fn key(&self) -> HttpStreamKey {
        match self { Self::Chunk { key, .. } | Self::Closed { key, .. } | Self::OpenFailed { key } => *key }
    }
}

// One reserved slot per admitted instance. A saturated shared chunk queue
// cannot drop a terminal message or force the host to wait for capacity.
// The worker and cancellation path race for this single-use permit.
#[derive(Clone)]
struct StreamTerminal(std::sync::Arc<std::sync::Mutex<Option<
    tokio::sync::mpsc::OwnedPermit<LoopbackStreamEvent>,
>>>);

impl StreamTerminal {
    fn reserve(tx: &tokio::sync::mpsc::Sender<LoopbackStreamEvent>) -> Result<Self, LoopbackVerifyError> {
        let permit = tx.clone().try_reserve_owned().map_err(|err| match err {
            tokio::sync::mpsc::error::TrySendError::Full(_) => LoopbackVerifyError::TooManyStreams,
            tokio::sync::mpsc::error::TrySendError::Closed(_) => LoopbackVerifyError::TransportError,
        })?;
        Ok(Self(std::sync::Arc::new(std::sync::Mutex::new(Some(permit)))))
    }

    fn publish(&self, ev: LoopbackStreamEvent) {
        let permit = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(permit) = permit { let _ = permit.send(ev); }
    }
}

// The guard is moved into the task before its first poll. All early or
// aborted opens retire their admission, without borrowing another stream ID.
struct StreamPumpTerminal {
    key: HttpStreamKey,
    terminal: StreamTerminal,
    opened: bool,
}

impl Drop for StreamPumpTerminal {
    fn drop(&mut self) {
        self.terminal.publish(if self.opened {
            LoopbackStreamEvent::Closed { key: self.key, error: Some("stream_error".into()) }
        } else {
            LoopbackStreamEvent::OpenFailed { key: self.key }
        });
    }
}

/// Shared `reqwest::Client` for generalized loopback HTTP proxy requests.
/// Always bypasses system proxies and disables redirects so loopback calls
/// never escape to external networks.
pub(super) fn loopback_http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .ok()
        })
        .as_ref()
}

/// Shared `reqwest::Client` for long-lived loopback NDJSON/HTTP streams.
/// Uses a bounded connect timeout (`5s`) with no total read timeout; streams
/// are strictly bounded by per-chunk caps, rate limiting, and explicit abort
/// handles owned by [`LoopbackHttpStreams`].
pub(super) fn loopback_stream_client() -> Option<&'static reqwest::Client> {
    static STREAM_CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    STREAM_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(STREAM_CONNECT_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

/// Parse and validate a loopback-only `http://` or `ws://` target URL.
pub(super) fn parse_loopback_target(raw: &str) -> Result<LoopbackTarget, LoopbackVerifyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err(LoopbackVerifyError::InvalidUrl);
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (LoopbackScheme::Http, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (LoopbackScheme::Ws, r)
    } else {
        return Err(LoopbackVerifyError::InvalidUrl);
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty()
        || authority.contains('@')
        || path.contains("..")
        || path.replace('\\', "/").to_ascii_lowercase().contains("/run/vela-npu/power")
    {
        return Err(LoopbackVerifyError::InvalidUrl);
    }
    let (host, port_str) = if let Some(ipv6_rest) = authority.strip_prefix('[') {
        let (h, p) = ipv6_rest
            .split_once("]:")
            .ok_or(LoopbackVerifyError::InvalidUrl)?;
        (h, p)
    } else {
        authority
            .rsplit_once(':')
            .ok_or(LoopbackVerifyError::InvalidUrl)?
    };
    let host_lower = host.to_ascii_lowercase();
    if !matches!(host_lower.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err(LoopbackVerifyError::NonLoopbackHost);
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| LoopbackVerifyError::InvalidUrl)?;
    if port < MIN_UNPRIVILEGED_PORT || port == DECKY_LOADER_PORT {
        return Err(LoopbackVerifyError::ForbiddenPort);
    }
    Ok(LoopbackTarget {
        scheme,
        host: host_lower,
        port,
        path: path.to_owned(),
    })
}

#[cfg(any(target_os = "linux", test))]
struct ProcListenRow {
    ip: String,
    port: u16,
    uid: u32,
    inode: u64,
    ipv6: bool,
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_net_listen(table: &str, ipv6: bool) -> Result<Vec<ProcListenRow>, LoopbackVerifyError> {
    let mut lines = table.lines();
    let header = lines.next().ok_or(LoopbackVerifyError::UnreadableProcfs)?;
    if !header.contains("local_address") {
        return Err(LoopbackVerifyError::UnreadableProcfs);
    }
    let mut rows = Vec::new();
    for line in lines {
        let cols: Vec<&str> = line.split_ascii_whitespace().collect();
        if cols.len() < 10 {
            return Err(LoopbackVerifyError::UnreadableProcfs);
        }
        if cols[3] != "0A" {
            continue;
        }
        let (ip, port_hex) = cols[1]
            .rsplit_once(':')
            .ok_or(LoopbackVerifyError::UnreadableProcfs)?;
        let port = u16::from_str_radix(port_hex, 16).map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
        let uid = cols[7].parse::<u32>().map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
        let inode = cols[9].parse::<u64>().map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
        rows.push(ProcListenRow {
            ip: ip.to_ascii_uppercase(),
            port,
            uid,
            inode,
            ipv6,
        });
    }
    Ok(rows)
}

#[cfg(any(target_os = "linux", test))]
fn is_loopback_proc_ip(ip: &str, ipv6: bool) -> bool {
    if ipv6 {
        matches!(
            ip,
            "00000000000000000000000001000000" | "0000000000000000FFFF00000100007F"
        )
    } else {
        ip == "0100007F"
    }
}

#[cfg(any(target_os = "linux", test))]
fn is_wildcard_proc_ip(ip: &str, ipv6: bool) -> bool {
    if ipv6 {
        ip == "00000000000000000000000000000000"
    } else {
        ip == "00000000"
    }
}

#[cfg(any(target_os = "linux", test))]
fn read_proc_status_ids(proc_root: &Path, pid: u32) -> Result<(u32, u32), LoopbackVerifyError> {
    let text = fs::read_to_string(proc_root.join(pid.to_string()).join("status"))
        .map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
    let mut ppid = None;
    let mut euid = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            ppid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix("Uid:") {
            // Real, Effective, Saved, Filesystem UIDs.
            euid = rest.split_ascii_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok());
        }
    }
    match (ppid, euid) {
        (Some(p), Some(u)) => Ok((p, u)),
        _ => Err(LoopbackVerifyError::UnreadableProcfs),
    }
}

#[cfg(any(target_os = "linux", test))]
fn find_pid_for_inode(proc_root: &Path, inode: u64) -> Result<u32, LoopbackVerifyError> {
    let needle = format!("socket:[{inode}]");
    let mut found = None;
    let entries = fs::read_dir(proc_root).map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path())
                && target.to_string_lossy() == needle
            {
                if found.is_some() && found != Some(pid) {
                    return Err(LoopbackVerifyError::AmbiguousListener);
                }
                found = Some(pid);
            }
        }
    }
    found.ok_or(LoopbackVerifyError::NotListening)
}

#[cfg(any(target_os = "linux", test))]
fn verify_loader_plugin_subtree(
    proc_root: &Path,
    pid: u32,
    expected_plugin: &str,
) -> Result<(), LoopbackVerifyError> {
    let env_bytes = fs::read(proc_root.join(pid.to_string()).join("environ"))
        .map_err(|_| LoopbackVerifyError::UnreadableProcfs)?;
    let mut env_matches = false;
    for entry in env_bytes.split(|&b| b == 0) {
        if let Some(val) = entry.strip_prefix(b"DECKY_PLUGIN_NAME=") {
            if val == expected_plugin.as_bytes() {
                env_matches = true;
            }
        } else if let Some(val) = entry.strip_prefix(b"DECKY_PLUGIN_DIR=") {
            if let Ok(path_str) = std::str::from_utf8(val)
                && Path::new(path_str)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|dir| dir.eq_ignore_ascii_case(expected_plugin))
            {
                env_matches = true;
            }
        }
    }
    if !env_matches {
        return Err(LoopbackVerifyError::PluginMismatch);
    }

    let mut current = pid;
    for _ in 0..MAX_TREE_DEPTH {
        let (ppid, _) = read_proc_status_ids(proc_root, current)?;
        if ppid == 0 || ppid == current {
            break;
        }
        if let Ok(comm_bytes) = fs::read(proc_root.join(ppid.to_string()).join("comm")) {
            let comm = String::from_utf8_lossy(&comm_bytes);
            let trimmed = comm.trim();
            if trimmed == "PluginLoader" || trimmed.starts_with("Decky Loader") {
                return Ok(());
            }
        }
        current = ppid;
    }
    Err(LoopbackVerifyError::NotLoaderOwned)
}

/// Verify a loopback listener in `proc_root` against `policy` without any
/// per-plugin version or SHA-256 hash pins.
#[cfg(any(target_os = "linux", test))]
pub(super) fn verify_loopback_listener_in_proc(
    proc_root: &Path,
    target: &LoopbackTarget,
    expected_uid: u32,
    policy: &LoopbackPolicy,
) -> Result<VerifiedLoopbackListener, LoopbackVerifyError> {
    let allow_root_clash = match policy {
        LoopbackPolicy::UserApprovedDaemon { port } => {
            if *port != target.port {
                return Err(LoopbackVerifyError::ForbiddenPort);
            }
            false
        }
        LoopbackPolicy::AllowlistedRootDaemon { plugin_name, port } => {
            if *port != target.port {
                return Err(LoopbackVerifyError::ForbiddenPort);
            }
            if !is_allowlisted_root_clash_plugin(plugin_name) {
                return Err(LoopbackVerifyError::WrongOwner);
            }
            true
        }
        LoopbackPolicy::PluginOwned { .. } => false,
    };

    let mut matching = Vec::new();
    for (rel, ipv6) in [("net/tcp", false), ("net/tcp6", true)] {
        match fs::read_to_string(proc_root.join(rel)) {
            Ok(table) => {
                for row in parse_proc_net_listen(&table, ipv6)? {
                    if row.port != target.port {
                        continue;
                    }
                    let ip_allowed = is_loopback_proc_ip(&row.ip, ipv6)
                        || (allow_root_clash && is_wildcard_proc_ip(&row.ip, ipv6));
                    if !ip_allowed {
                        return Err(LoopbackVerifyError::AmbiguousListener);
                    }
                    matching.push(row);
                }
            }
            Err(e) if ipv6 && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(LoopbackVerifyError::UnreadableProcfs),
        }
    }

    if matching.is_empty() {
        return Err(LoopbackVerifyError::NotListening);
    }
    let listen = if matching.len() == 1 {
        &matching[0]
    } else if matching.len() == 2
        && matching[0].ipv6 != matching[1].ipv6
        && matching[0].uid == matching[1].uid
    {
        // Deduplicate IPv4+IPv6 dual-stack listeners owned by the same UID on
        // the same port (e.g. mihomo binding 127.0.0.1:9090 + [::1]:9090 or
        // 0.0.0.0:9090 + [::]:9090).
        let want_ipv6 = target.host == "::1";
        matching
            .iter()
            .find(|row| row.ipv6 == want_ipv6)
            .unwrap_or(&matching[0])
    } else {
        return Err(LoopbackVerifyError::AmbiguousListener);
    };

    let pid = if listen.uid == expected_uid {
        let pid = find_pid_for_inode(proc_root, listen.inode)?;
        let (_, proc_euid) = read_proc_status_ids(proc_root, pid)?;
        if proc_euid != expected_uid {
            return Err(LoopbackVerifyError::WrongOwner);
        }
        pid
    } else if listen.uid == 0 && allow_root_clash {
        procfs::find_allowlisted_root_daemon_pid(proc_root, &["mihomo", "clash"])
            .map_err(|_| LoopbackVerifyError::WrongOwner)?
    } else {
        return Err(LoopbackVerifyError::WrongOwner);
    };

    if let LoopbackPolicy::PluginOwned { plugin_name } = policy {
        verify_loader_plugin_subtree(proc_root, pid, plugin_name)?;
    }
    Ok(VerifiedLoopbackListener {
        pid,
        #[cfg(test)]
        inode: listen.inode,
        #[cfg(test)]
        port: listen.port,
        #[cfg(test)]
        ipv6: listen.ipv6,
    })
}

/// Convenience wrapper verifying against the real `/proc` filesystem and
/// current effective UID.
pub(super) fn verify_loopback_listener(
    target: &LoopbackTarget,
    policy: &LoopbackPolicy,
) -> Result<VerifiedLoopbackListener, LoopbackVerifyError> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: geteuid has no preconditions and never fails on Linux.
        let uid = unsafe { libc::geteuid() };
        verify_loopback_listener_in_proc(Path::new("/proc"), target, uid, policy)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target, policy);
        Err(LoopbackVerifyError::UnreadableProcfs)
    }
}

/// Verify a generalized loopback WebSocket target against `proc_root` for
/// `plugin_name`. Unconditionally blocks `Odin3 NPU Power`, port `1337`,
/// privileged ports `< 1024`, non-loopback hosts, fragments, userinfo, and
/// `/run/vela-npu/power/`.
///
/// Ownership check accepts either:
/// 1. A Loader-owned plugin subtree matching `plugin_name`, OR
/// 2. A same-UID user daemon or allowlisted root `mihomo`/`clash` daemon.
#[cfg(any(target_os = "linux", test))]
pub(super) fn verify_loopback_ws_in_proc(
    proc_root: &Path,
    plugin_name: &str,
    raw_url: &str,
    expected_uid: u32,
) -> Result<(LoopbackTarget, VerifiedLoopbackListener, bool), LoopbackVerifyError> {
    if super::grants::is_npu_plugin(plugin_name) {
        return Err(LoopbackVerifyError::ForbiddenPort);
    }
    let target = declaration::validate_loopback_ws_url(raw_url).ok_or(LoopbackVerifyError::InvalidUrl)?;
    if !declaration::allows_general_proxy(plugin_name, target.port) {
        return Err(LoopbackVerifyError::ForbiddenPort);
    }
    let plugin_policy = LoopbackPolicy::PluginOwned {
        plugin_name: plugin_name.to_owned(),
    };
    if let Ok(listener) = verify_loopback_listener_in_proc(proc_root, &target, expected_uid, &plugin_policy) {
        return Ok((target, listener, false));
    }
    let fallback_policy = loopback_policy_for_plugin(plugin_name, target.port);
    let allow_root = matches!(fallback_policy, LoopbackPolicy::AllowlistedRootDaemon { .. });
    let listener = verify_loopback_listener_in_proc(proc_root, &target, expected_uid, &fallback_policy)?;
    Ok((target, listener, allow_root))
}

/// Live `/proc` wrapper for [`verify_loopback_ws_in_proc`].
pub(super) fn verify_loopback_ws_for_plugin(
    plugin_name: &str,
    raw_url: &str,
) -> Result<(LoopbackTarget, VerifiedLoopbackListener, bool), LoopbackVerifyError> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: geteuid has no preconditions and never fails on Linux.
        let uid = unsafe { libc::geteuid() };
        verify_loopback_ws_in_proc(Path::new("/proc"), plugin_name, raw_url, uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (plugin_name, raw_url);
        Err(LoopbackVerifyError::UnreadableProcfs)
    }
}

/// Returns `true` for HTTP header names that may carry secrets/credentials and
/// must be redacted from logs, diagnostics, and untrusted reflections.
pub(super) fn is_sensitive_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-decky-auth"
            | "x-api-key"
            | "x-auth-token"
    )
}

/// Returns a copy of `headers` with sensitive credential values replaced by
/// `"[REDACTED]"`. Safe for diagnostic/error inspection.
#[cfg(test)]
pub(super) fn redact_http_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            if is_sensitive_header(k) {
                (k.clone(), "[REDACTED]".to_owned())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

fn parse_loopback_http_target(raw: &str) -> Result<LoopbackTarget, LoopbackVerifyError> {
    let target = parse_loopback_target(raw)?;
    if target.scheme != LoopbackScheme::Http {
        return Err(LoopbackVerifyError::InvalidUrl);
    }
    Ok(target)
}

fn parse_http_method(raw: &str) -> Result<reqwest::Method, LoopbackVerifyError> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "" | "GET" => Ok(reqwest::Method::GET),
        "HEAD" => Ok(reqwest::Method::HEAD),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "DELETE" => Ok(reqwest::Method::DELETE),
        _ => Err(LoopbackVerifyError::InvalidMethod),
    }
}

fn format_loopback_endpoint(target: &LoopbackTarget) -> String {
    let host = if target.host == "::1" {
        "[::1]"
    } else {
        target.host.as_str()
    };
    format!("http://{host}:{}{}", target.port, target.path)
}

fn build_http_request(
    client: &reqwest::Client,
    target: &LoopbackTarget,
    req: &LoopbackHttpRequest,
) -> Result<reqwest::RequestBuilder, LoopbackVerifyError> {
    let method = parse_http_method(&req.method)?;
    if req.headers.len() > MAX_HTTP_HEADERS {
        return Err(LoopbackVerifyError::InvalidHeader);
    }
    if let Some(body) = &req.body
        && body.len() > MAX_HTTP_REQUEST_BODY_BYTES
    {
        return Err(LoopbackVerifyError::ResponseTooLarge);
    }
    let endpoint = format_loopback_endpoint(target);
    let mut builder = client.request(method.clone(), &endpoint);
    for (raw_name, raw_value) in &req.headers {
        let name_trimmed = raw_name.trim();
        if name_trimmed.is_empty()
            || name_trimmed.len() > MAX_HEADER_NAME_BYTES
            || raw_value.len() > MAX_HEADER_VALUE_BYTES
            || name_trimmed.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
            || raw_value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            return Err(LoopbackVerifyError::InvalidHeader);
        }
        let lower = name_trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "proxy-authorization"
                | "proxy-connection"
        ) {
            continue;
        }
        let header_name = reqwest::header::HeaderName::from_bytes(name_trimmed.as_bytes())
            .map_err(|_| LoopbackVerifyError::InvalidHeader)?;
        let header_value = reqwest::header::HeaderValue::from_str(raw_value)
            .map_err(|_| LoopbackVerifyError::InvalidHeader)?;
        builder = builder.header(header_name, header_value);
    }
    if let Some(body) = &req.body
        && !matches!(method, reqwest::Method::GET | reqwest::Method::HEAD)
    {
        builder = builder.body(body.clone());
    }
    Ok(builder)
}

fn collect_response_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, value) in headers.iter() {
        if out.len() >= MAX_HTTP_HEADERS {
            break;
        }
        let key = name.as_str();
        if is_sensitive_header(key) {
            continue;
        }
        if let Ok(val) = value.to_str()
            && val.len() <= MAX_HEADER_VALUE_BYTES
            && !val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            out.push((key.to_owned(), val.to_owned()));
        }
    }
    out
}

/// Decodes arbitrary byte chunks into UTF-8 strings bounded to
/// `<= MAX_HTTP_CHUNK_BYTES`, preserving incomplete multi-byte UTF-8 sequences
/// in `pending` across chunk boundaries and replacing genuinely invalid bytes
/// with U+FFFD.
fn decode_utf8_chunks(pending: &mut Vec<u8>, input: &[u8], max_chunk_bytes: usize) -> Vec<String> {
    let max_chunk_bytes = max_chunk_bytes.max(4);
    let mut out = Vec::new();
    let mut combined = Vec::with_capacity(pending.len().saturating_add(input.len()));
    combined.extend_from_slice(pending);
    pending.clear();
    combined.extend_from_slice(input);

    let mut slice = combined.as_slice();
    while !slice.is_empty() {
        let mut emitted = String::new();
        while !slice.is_empty() && emitted.len() < max_chunk_bytes {
            let budget = max_chunk_bytes.saturating_sub(emitted.len());
            let take = slice.len().min(budget);
            match std::str::from_utf8(&slice[..take]) {
                Ok(valid) => {
                    emitted.push_str(valid);
                    slice = &slice[take..];
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        // SAFETY: `valid_up_to` is guaranteed valid UTF-8 by `from_utf8`.
                        if let Ok(valid) = std::str::from_utf8(&slice[..valid_up_to]) {
                            emitted.push_str(valid);
                        }
                        slice = &slice[valid_up_to..];
                    } else if let Some(invalid_len) = err.error_len() {
                        let replacement = char::REPLACEMENT_CHARACTER;
                        if budget < replacement.len_utf8() {
                            // Leave these bytes for the next piece; replacement
                            // can be wider than the original invalid sequence.
                            break;
                        }
                        emitted.push(replacement);
                        slice = &slice[invalid_len..];
                    } else if take < slice.len() {
                        // Split fell inside a multi-byte UTF-8 sequence; emit current
                        // buffer so the next iteration has the full budget for this char.
                        if !emitted.is_empty() {
                            break;
                        }
                        // Budget was < 4 bytes (impossible with max(4)), fall back safely.
                        emitted.push('\u{FFFD}');
                        slice = &slice[1..];
                    } else {
                        // Incomplete multi-byte sequence at the end of `input`: carry over.
                        pending.extend_from_slice(slice);
                        slice = &[];
                    }
                }
            }
        }
        if !emitted.is_empty() {
            out.push(emitted);
        }
    }
    out
}

struct ActiveHttpStream {
    key: HttpStreamKey,
    abort: tokio::task::AbortHandle,
    terminal: StreamTerminal,
    closing: bool,
}

impl ActiveHttpStream {
    fn close(&mut self) -> bool {
        if self.closing { return false; }
        self.closing = true;
        self.terminal.publish(LoopbackStreamEvent::Closed { key: self.key, error: None });
        self.abort.abort();
        true
    }
}

/// Manages bounded, procfs-verified loopback HTTP requests and cancellable
/// NDJSON/text streams for a single Decky plugin view.
///
/// Tracks up to [`MAX_HTTP_STREAMS_PER_VIEW`] active abort handles and aborts
/// all in-flight streams cleanly on [`Drop`].
pub(super) struct LoopbackHttpStreams {
    active: BTreeMap<u64, ActiveHttpStream>,
    next_instance: u64,
}

impl Default for LoopbackHttpStreams {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LoopbackHttpStreams {
    fn drop(&mut self) {
        self.close_all();
    }
}

impl LoopbackHttpStreams {
    pub(super) fn new() -> Self {
        Self {
            active: BTreeMap::new(),
            next_instance: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn active_count(&self) -> usize {
        self.active.values().filter(|entry| !entry.closing && !entry.abort.is_finished()).count()
    }

    fn admission_key(&mut self, stream_id: u64, generation: u64) -> Result<HttpStreamKey, LoopbackVerifyError> {
        // Keep a retiring ID reserved until its terminal receipt is consumed;
        // task completion is not evidence that its FIFO was already drained.
        if stream_id == 0 || self.active.contains_key(&stream_id) {
            return Err(LoopbackVerifyError::InvalidUrl);
        }
        if self.active.len() >= MAX_HTTP_STREAMS_PER_VIEW {
            return Err(LoopbackVerifyError::TooManyStreams);
        }
        self.next_instance = self.next_instance.checked_add(1).ok_or(LoopbackVerifyError::TooManyStreams)?;
        Ok(HttpStreamKey { stream_id, instance: self.next_instance, generation })
    }

    /// Only packets for the exact instance can reach the renderer. Old
    /// chunks are retired at context/explicit cancellation, but its terminal
    /// is still delivered once before that wire ID may be reused. Natural
    /// EOF follows the valid chunks on the same bounded FIFO.
    pub(super) fn take_event(&mut self, ev: LoopbackStreamEvent, generation: u64) -> Option<LoopbackStreamEvent> {
        let key = ev.key();
        let entry = self.active.get(&key.stream_id)?;
        if entry.key != key { return None; }
        match &ev {
            LoopbackStreamEvent::Chunk { .. } =>
                (!entry.closing && key.generation == generation).then_some(ev),
            LoopbackStreamEvent::Closed { .. } => {
                self.active.remove(&key.stream_id);
                Some(ev)
            }
            LoopbackStreamEvent::OpenFailed { .. } => {
                self.active.remove(&key.stream_id);
                None
            }
        }
    }

    /// Execute a single bounded (`<= 4 MiB`) loopback HTTP request against a
    /// procfs-verified loopback listener (`port >= 1024 && port != 1337`).
    #[cfg(test)]
    pub(super) async fn execute_oneshot(
        req: &LoopbackHttpRequest,
    ) -> Result<LoopbackHttpResponse, LoopbackVerifyError> {
        Self::execute_oneshot_for_plugin("", req).await
    }

    /// Execute a single bounded (`<= 4 MiB`) loopback HTTP request for
    /// `plugin_name` against a procfs-verified loopback listener.
    pub(super) async fn execute_oneshot_for_plugin(
        plugin_name: &str,
        req: &LoopbackHttpRequest,
    ) -> Result<LoopbackHttpResponse, LoopbackVerifyError> {
        let target = parse_loopback_http_target(&req.url)?;
        if !declaration::allows_general_proxy(plugin_name, target.port) {
            return Err(LoopbackVerifyError::ForbiddenPort);
        }
        let verify_target = target.clone();
        let policy = loopback_policy_for_plugin(plugin_name, target.port);
        tokio::task::spawn_blocking(move || verify_loopback_listener(&verify_target, &policy))
            .await
            .map_err(|_| LoopbackVerifyError::UnreadableProcfs)??;

        let client = loopback_http_client().ok_or(LoopbackVerifyError::TransportError)?;
        let builder = build_http_request(client, &target, req)?;
        let mut resp = builder
            .send()
            .await
            .map_err(|_| LoopbackVerifyError::TransportError)?;

        let status = resp.status().as_u16();
        let status_text = resp.status().canonical_reason().unwrap_or("").to_owned();
        let headers = collect_response_headers(resp.headers());

        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| LoopbackVerifyError::TransportError)?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_ONESHOT_RESPONSE_BYTES {
                return Err(LoopbackVerifyError::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }

        let body = String::from_utf8_lossy(&bytes).into_owned();
        Ok(LoopbackHttpResponse {
            status,
            status_text,
            headers,
            body,
        })
    }

    /// Spawn a non-blocking loopback HTTP/NDJSON stream open+pump task so the
    /// caller's event loop never blocks while procfs verification or response
    /// headers are in flight. Returns a oneshot receiver yielding the initial
    /// response headers (or error) while registering an abort handle immediately
    /// so `close_stream` / `close_all` / `Drop` can cancel even a slow open.
    pub(super) fn spawn_open_stream(
        &mut self,
        plugin_name: &str,
        stream_id: u64,
        generation: u64,
        req: LoopbackHttpRequest,
        tx: tokio::sync::mpsc::Sender<LoopbackStreamEvent>,
    ) -> Result<
        tokio::sync::oneshot::Receiver<Result<LoopbackHttpResponse, LoopbackVerifyError>>,
        LoopbackVerifyError,
    > {
        let key = self.admission_key(stream_id, generation)?;
        let target = parse_loopback_http_target(&req.url)?;
        if !declaration::allows_general_proxy(plugin_name, target.port) {
            return Err(LoopbackVerifyError::ForbiddenPort);
        }
        let policy = loopback_policy_for_plugin(plugin_name, target.port);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let terminal = StreamTerminal::reserve(&tx)?;
        let mut pump_terminal = StreamPumpTerminal { key, terminal: terminal.clone(), opened: false };
        let task_tx = tx.clone();

        let handle = tokio::spawn(async move {
            let verify_target = target.clone();
            let verify_res = tokio::task::spawn_blocking(move || {
                verify_loopback_listener(&verify_target, &policy)
            })
            .await
            .map_err(|_| LoopbackVerifyError::UnreadableProcfs)
            .and_then(|res| res);
            if let Err(err) = verify_res {
                let _ = ready_tx.send(Err(err));
                return;
            }

            let Some(client) = loopback_stream_client() else {
                let _ = ready_tx.send(Err(LoopbackVerifyError::TransportError));
                return;
            };
            let builder = match build_http_request(client, &target, &req) {
                Ok(b) => b,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            let mut resp = match tokio::time::timeout(STREAM_OPEN_HEADER_TIMEOUT, builder.send()).await {
                Ok(Ok(resp)) => resp,
                _ => {
                    let _ = ready_tx.send(Err(LoopbackVerifyError::TransportError));
                    return;
                }
            };

            let status = resp.status().as_u16();
            let status_text = resp.status().canonical_reason().unwrap_or("").to_owned();
            let headers = collect_response_headers(resp.headers());

            if ready_tx
                .send(Ok(LoopbackHttpResponse {
                    status,
                    status_text,
                    headers,
                    body: String::new(),
                }))
                .is_err()
            {
                return;
            }

            pump_terminal.opened = true;
            let mut pending = Vec::new();
            let mut rate = protocol::RateGate::new(
                Instant::now(),
                MAX_STREAM_CHUNKS_PER_SEC,
                MAX_STREAM_BYTES_PER_SEC,
            );
            let close_error = loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        let mut rate_limited = false;
                        for piece in decode_utf8_chunks(&mut pending, &chunk, MAX_HTTP_CHUNK_BYTES) {
                            if !rate.allow(Instant::now(), piece.len()) {
                                rate_limited = true;
                                break;
                            }
                            if task_tx
                                .send(LoopbackStreamEvent::Chunk {
                                    key,
                                    data: piece,
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        if rate_limited {
                            break Some("rate_limited".to_owned());
                        }
                    }
                    Ok(None) => {
                        if !pending.is_empty() {
                            let tail = String::from_utf8_lossy(&pending).into_owned();
                            if task_tx
                                .send(LoopbackStreamEvent::Chunk {
                                    key,
                                    data: tail,
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        break None;
                    }
                    Err(_) => break Some("stream_error".to_owned()),
                }
            };
            pump_terminal.terminal.publish(LoopbackStreamEvent::Closed {
                key,
                error: close_error,
            });
        });

        self.active.insert(
            stream_id,
            ActiveHttpStream {
                key,
                abort: handle.abort_handle(),
                terminal,
                closing: false,
            },
        );
        Ok(ready_rx)
    }

    #[cfg(test)]
    pub(super) async fn open_stream(
        &mut self,
        stream_id: u64,
        req: LoopbackHttpRequest,
        tx: tokio::sync::mpsc::Sender<LoopbackStreamEvent>,
    ) -> Result<LoopbackHttpResponse, LoopbackVerifyError> {
        let ready_rx = self.spawn_open_stream("", stream_id, 0, req, tx)?;
        ready_rx
            .await
            .map_err(|_| LoopbackVerifyError::TransportError)?
    }

    pub(super) fn close_stream(&mut self, stream_id: u64) -> bool {
        self.active.get_mut(&stream_id).is_some_and(ActiveHttpStream::close)
    }

    pub(super) fn close_all(&mut self) {
        for entry in self.active.values_mut() { entry.close(); }
    }

    #[cfg(test)]
    fn register_test_stream(
        &mut self,
        stream_id: u64,
        abort: tokio::task::AbortHandle,
        tx: tokio::sync::mpsc::Sender<LoopbackStreamEvent>,
    ) -> Result<HttpStreamKey, LoopbackVerifyError> {
        self.register_test_stream_for(stream_id, 0, abort, tx)
    }

    #[cfg(test)]
    pub(super) fn register_test_stream_for(
        &mut self,
        stream_id: u64,
        generation: u64,
        abort: tokio::task::AbortHandle,
        tx: tokio::sync::mpsc::Sender<LoopbackStreamEvent>,
    ) -> Result<HttpStreamKey, LoopbackVerifyError> {
        let key = self.admission_key(stream_id, generation)?;
        let terminal = StreamTerminal::reserve(&tx)?;
        self.active.insert(stream_id, ActiveHttpStream { key, abort, terminal, closing: false });
        Ok(key)
    }
}

#[cfg(test)]
mod generic_proxy_tests {
    use super::*;

    #[test]
    fn parses_general_loopback_targets_and_blocks_loader_and_external_hosts() {
        let wc = parse_loopback_target("ws://localhost:8887/").unwrap();
        assert_eq!(wc.scheme, LoopbackScheme::Ws);
        assert_eq!(wc.port, 8887);

        let clash = parse_loopback_target("http://127.0.0.1:9090/proxies").unwrap();
        assert_eq!(clash.scheme, LoopbackScheme::Http);
        assert_eq!(clash.port, 9090);
        assert_eq!(clash.path, "/proxies");

        let v6 = parse_loopback_target("http://[::1]:9090/version").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 9090);

        // Loader control port 1337 and privileged ports are always forbidden.
        assert_eq!(
            parse_loopback_target("http://127.0.0.1:1337/auth/token"),
            Err(LoopbackVerifyError::ForbiddenPort)
        );
        assert_eq!(
            parse_loopback_target("ws://127.0.0.1:1337/ws"),
            Err(LoopbackVerifyError::ForbiddenPort)
        );
        assert_eq!(
            parse_loopback_target("http://127.0.0.1:80/"),
            Err(LoopbackVerifyError::ForbiddenPort)
        );
        // External hosts, userinfo, and traversal paths are rejected.
        assert_eq!(
            parse_loopback_target("http://10.0.0.2:9090/"),
            Err(LoopbackVerifyError::NonLoopbackHost)
        );
        assert_eq!(
            parse_loopback_target("https://127.0.0.1:9090/"),
            Err(LoopbackVerifyError::InvalidUrl)
        );
        assert_eq!(
            parse_loopback_target("http://127.0.0.1:9090/../secret"),
            Err(LoopbackVerifyError::InvalidUrl)
        );
        assert_eq!(
            parse_loopback_target("http://127.0.0.1:9090/run/vela-npu/power/mode"),
            Err(LoopbackVerifyError::InvalidUrl)
        );
    }

    #[cfg(unix)]
    #[test]
    fn procfs_verifies_plugin_owned_and_user_approved_daemons_without_version_pins() {
        let root = tempfile::tempdir().unwrap();
        let proc = root.path();
        fs::create_dir_all(proc.join("net")).unwrap();
        fs::create_dir_all(proc.join("100")).unwrap();
        fs::create_dir_all(proc.join("200/fd")).unwrap();
        fs::create_dir_all(proc.join("300/fd")).unwrap();

        // Port 8887 (0x22B7) -> inode 5001 (Wine Cellar any version, child of PluginLoader PID 100)
        // Port 9090 (0x2382) -> inode 5002 (Clash Mihomo user daemon PID 300)
        let tcp = "\
sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
0: 0100007F:22B7 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5001
1: 0100007F:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5002
";
        fs::write(proc.join("net/tcp"), tcp).unwrap();

        // PID 100: PluginLoader
        fs::write(proc.join("100/comm"), b"PluginLoader\n").unwrap();
        fs::write(proc.join("100/status"), "PPid:\t1\nUid:\t1000\t1000\t1000\t1000\n").unwrap();

        // PID 200: Wine Cellar backend (any version, no hash pin)
        fs::write(proc.join("200/status"), "PPid:\t100\nUid:\t1000\t1000\t1000\t1000\n").unwrap();
        fs::write(
            proc.join("200/environ"),
            b"DECKY_PLUGIN_NAME=Wine Cellar\0DECKY_PLUGIN_DIR=/home/deck/homebrew/plugins/Wine Cellar\0",
        )
        .unwrap();
        std::os::unix::fs::symlink("socket:[5001]", proc.join("200/fd/3")).unwrap();

        // PID 300: User-approved Clash Mihomo daemon (not under PluginLoader)
        fs::write(proc.join("300/status"), "PPid:\t1\nUid:\t1000\t1000\t1000\t1000\n").unwrap();
        std::os::unix::fs::symlink("socket:[5002]", proc.join("300/fd/4")).unwrap();

        let wc_target = parse_loopback_target("ws://localhost:8887/").unwrap();
        let wc_verified = verify_loopback_listener_in_proc(
            proc,
            &wc_target,
            1000,
            &LoopbackPolicy::PluginOwned {
                plugin_name: "Wine Cellar".into(),
            },
        )
        .unwrap();
        assert_eq!(wc_verified.pid, 200);
        assert_eq!(wc_verified.inode, 5001);
        assert_eq!(wc_verified.port, 8887);

        // Wrong plugin name is rejected.
        assert_eq!(
            verify_loopback_listener_in_proc(
                proc,
                &wc_target,
                1000,
                &LoopbackPolicy::PluginOwned {
                    plugin_name: "Other Plugin".into(),
                },
            ),
            Err(LoopbackVerifyError::PluginMismatch)
        );

        // Wrong UID is rejected.
        assert_eq!(
            verify_loopback_listener_in_proc(
                proc,
                &wc_target,
                1001,
                &LoopbackPolicy::PluginOwned {
                    plugin_name: "Wine Cellar".into(),
                },
            ),
            Err(LoopbackVerifyError::WrongOwner)
        );

        // User-approved daemon (Clash Mihomo :9090) verifies cleanly.
        let clash_target = parse_loopback_target("http://127.0.0.1:9090/version").unwrap();
        let clash_verified = verify_loopback_listener_in_proc(
            proc,
            &clash_target,
            1000,
            &LoopbackPolicy::UserApprovedDaemon { port: 9090 },
        )
        .unwrap();
        assert_eq!(clash_verified.pid, 300);
        assert_eq!(clash_verified.inode, 5002);
    }

    #[test]
    fn http_target_parser_and_method_validation_block_unsafe_inputs() {
        assert!(parse_loopback_http_target("http://127.0.0.1:9090/configs").is_ok());
        assert!(parse_loopback_http_target("http://localhost:9090/traffic").is_ok());
        assert!(parse_loopback_http_target("http://[::1]:9090/memory").is_ok());

        // ws:// is rejected for HTTP proxy calls.
        assert_eq!(
            parse_loopback_http_target("ws://127.0.0.1:8887/"),
            Err(LoopbackVerifyError::InvalidUrl)
        );
        // Port 1337, privileged ports (< 1024), and external hosts are blocked.
        assert_eq!(
            parse_loopback_http_target("http://127.0.0.1:1337/auth/token"),
            Err(LoopbackVerifyError::ForbiddenPort)
        );
        assert_eq!(
            parse_loopback_http_target("http://localhost:1023/"),
            Err(LoopbackVerifyError::ForbiddenPort)
        );
        assert_eq!(
            parse_loopback_http_target("http://192.168.1.5:9090/configs"),
            Err(LoopbackVerifyError::NonLoopbackHost)
        );

        for ok_method in ["", "GET", "get", "HEAD", "POST", "PUT", "PATCH", "DELETE"] {
            assert!(parse_http_method(ok_method).is_ok(), "method {ok_method}");
        }
        for bad_method in ["CONNECT", "TRACE", "OPTIONS", "PROPFIND"] {
            assert_eq!(
                parse_http_method(bad_method),
                Err(LoopbackVerifyError::InvalidMethod)
            );
        }
    }

    #[test]
    fn header_redaction_masks_sensitive_credentials_and_strips_response_secrets() {
        let input = vec![
            ("Authorization".to_owned(), "Bearer super-secret-clash-token".to_owned()),
            ("x-decky-auth".to_owned(), "uuid-1234".to_owned()),
            ("Cookie".to_owned(), "sid=secret".to_owned()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ];
        let redacted = redact_http_headers(&input);
        assert_eq!(redacted[0], ("Authorization".to_owned(), "[REDACTED]".to_owned()));
        assert_eq!(redacted[1], ("x-decky-auth".to_owned(), "[REDACTED]".to_owned()));
        assert_eq!(redacted[2], ("Cookie".to_owned(), "[REDACTED]".to_owned()));
        assert_eq!(
            redacted[3],
            ("Content-Type".to_owned(), "application/json".to_owned())
        );

        let mut map = reqwest::header::HeaderMap::new();
        map.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        map.insert(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static("secret=1"),
        );
        map.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_static("Bearer leak"),
        );
        let collected = collect_response_headers(&map);
        assert_eq!(
            collected,
            vec![("content-type".to_owned(), "application/json".to_owned())]
        );

        // Redacted error codes are short static strings with zero secret leakage.
        assert_eq!(LoopbackVerifyError::ForbiddenPort.redacted_code(), "forbidden_port");
        assert_eq!(LoopbackVerifyError::TooManyStreams.redacted_code(), "too_many_streams");
    }

    #[test]
    fn decode_utf8_chunks_preserves_multibyte_boundaries_and_caps_chunk_size() {
        let mut pending = Vec::new();
        // Split 3-byte UTF-8 character '中' (E4 B8 AD) across two chunks.
        let part1 = decode_utf8_chunks(&mut pending, b"hi\xE4\xB8", MAX_HTTP_CHUNK_BYTES);
        assert_eq!(part1, vec!["hi".to_owned()]);
        assert_eq!(pending, vec![0xE4, 0xB8]);

        let part2 = decode_utf8_chunks(&mut pending, b"\xAD!", MAX_HTTP_CHUNK_BYTES);
        assert_eq!(part2, vec!["中!".to_owned()]);
        assert!(pending.is_empty());

        // Large payload is split into pieces each <= MAX_HTTP_CHUNK_BYTES.
        let large = vec![b'a'; MAX_HTTP_CHUNK_BYTES * 2 + 17];
        let pieces = decode_utf8_chunks(&mut pending, &large, MAX_HTTP_CHUNK_BYTES);
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|p| p.len() <= MAX_HTTP_CHUNK_BYTES));
        assert_eq!(pieces.iter().map(String::len).sum::<usize>(), large.len());
    }

    #[test]
    fn w52_lossy_utf8_stream_pieces_respect_remaining_budget() {
        let limit = 4;
        for prefix_len in [limit - 2, limit - 1] {
            let mut bytes = vec![b'a'; prefix_len];
            bytes.extend_from_slice(b"\xFF\xE4\xB8\xAD!");
            let mut pending = Vec::new();
            let pieces = decode_utf8_chunks(&mut pending, &bytes, limit);
            assert!(pending.is_empty());
            assert!(pieces.iter().all(|piece| piece.len() <= limit));
            assert_eq!(pieces.concat(), String::from_utf8_lossy(&bytes));
        }
    }

    #[tokio::test]
    async fn m57s_full_fifo_reliable_terminal_and_reused_id_rejects_late_packets() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let mut streams = LoopbackHttpStreams::new();
        let task = tokio::spawn(std::future::pending::<()>());
        let old = streams.register_test_stream_for(12, 1, task.abort_handle(), tx.clone()).unwrap();
        tx.try_send(LoopbackStreamEvent::Chunk { key: old, data: "queued".into() }).unwrap();
        assert_eq!(tx.capacity(), 0); // one queued payload and one terminal reservation
        assert!(streams.close_stream(12));
        assert!(!streams.close_stream(12));
        assert_eq!(streams.active_count(), 0);
        assert_eq!(streams.admission_key(12, 1), Err(LoopbackVerifyError::InvalidUrl));
        assert!(streams.take_event(rx.try_recv().unwrap(), 1).is_none());
        let close = LoopbackStreamEvent::Closed { key: old, error: None };
        assert_eq!(streams.take_event(rx.try_recv().unwrap(), 1), Some(close.clone()));
        assert!(rx.try_recv().is_err());
        assert!(task.await.unwrap_err().is_cancelled());

        let new_task = tokio::spawn(std::future::pending::<()>());
        let new = streams.register_test_stream_for(12, 1, new_task.abort_handle(), tx.clone()).unwrap();
        assert_ne!(old, new); // reuse in the *same* context, not only a generation change
        assert!(streams.take_event(LoopbackStreamEvent::Chunk { key: old, data: "late".into() }, 1).is_none());
        assert!(streams.take_event(close, 1).is_none());
        let fresh = LoopbackStreamEvent::Chunk { key: new, data: "new".into() };
        assert_eq!(streams.take_event(fresh.clone(), 1), Some(fresh));
        assert!(streams.close_stream(12));
        assert_eq!(streams.take_event(rx.try_recv().unwrap(), 1),
            Some(LoopbackStreamEvent::Closed { key: new, error: None }));
        assert!(new_task.await.unwrap_err().is_cancelled());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn m57s_natural_eof_preserves_fifo_and_failed_open_retires_without_wire_close() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(3);
        let mut streams = LoopbackHttpStreams::new();
        let task = tokio::spawn(std::future::pending::<()>());
        let key = streams.register_test_stream_for(9, 5, task.abort_handle(), tx.clone()).unwrap();
        let terminal = streams.active[&9].terminal.clone();
        let pump = StreamPumpTerminal { key, terminal: terminal.clone(), opened: true };
        for data in ["first", "second"] {
            tx.try_send(LoopbackStreamEvent::Chunk { key, data: data.into() }).unwrap();
        }
        assert_eq!(tx.capacity(), 0);
        terminal.publish(LoopbackStreamEvent::Closed { key, error: None });
        drop(pump); // the guard cannot overwrite normal EOF with its failure fallback
        for data in ["first", "second"] {
            assert_eq!(streams.take_event(rx.try_recv().unwrap(), 5),
                Some(LoopbackStreamEvent::Chunk { key, data: data.into() }));
        }
        assert_eq!(streams.take_event(rx.try_recv().unwrap(), 5),
            Some(LoopbackStreamEvent::Closed { key, error: None }));
        assert!(rx.try_recv().is_err());
        assert!(!streams.close_stream(9));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let fail_task = tokio::spawn(std::future::pending::<()>());
        let failed = streams.register_test_stream_for(9, 6, fail_task.abort_handle(), tx.clone()).unwrap();
        drop(StreamPumpTerminal { key: failed, terminal: streams.active[&9].terminal.clone(), opened: false });
        assert_eq!(streams.admission_key(9, 6), Err(LoopbackVerifyError::InvalidUrl));
        let failed_ev = rx.try_recv().unwrap();
        assert_eq!(failed_ev, LoopbackStreamEvent::OpenFailed { key: failed });
        assert!(streams.take_event(failed_ev, 6).is_none());
        assert!(!streams.close_stream(9));
        assert!(rx.try_recv().is_err());
        fail_task.abort();
        assert!(fail_task.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn m57s_context_guard_denies_an_old_chunk_even_before_close() {
        let (tx, _rx) = tokio::sync::mpsc::channel(2);
        let task = tokio::spawn(std::future::pending::<()>());
        let mut streams = LoopbackHttpStreams::new();
        let key = streams.register_test_stream_for(1, 1, task.abort_handle(), tx).unwrap();
        assert!(streams.take_event(LoopbackStreamEvent::Chunk { key, data: "old".into() }, 2).is_none());
        streams.close_all();
        assert!(task.await.unwrap_err().is_cancelled());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m57s_unpolled_pump_abort_retires_exact_pending_open() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut streams = LoopbackHttpStreams::new();
        let key = streams.admission_key(42, 3).unwrap();
        let terminal = StreamTerminal::reserve(&tx).unwrap();
        let pump = StreamPumpTerminal { key, terminal: terminal.clone(), opened: false };
        // Keep the actual guard inside an unpolled task. Explicit close
        // consumes its only terminal reservation even if abort drops it.
        let task = tokio::spawn(async move {
            let _guard = pump;
            std::future::pending::<()>().await;
        });
        streams.active.insert(42, ActiveHttpStream { key, abort: task.abort_handle(), terminal, closing: false });
        assert_eq!(tx.capacity(), 0);
        assert!(streams.close_stream(42));
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(streams.take_event(rx.try_recv().unwrap(), 3),
            Some(LoopbackStreamEvent::Closed { key, error: None }));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn loopback_http_streams_enforces_max_streams_and_aborts_on_drop() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let mut streams = LoopbackHttpStreams::new();
        let mut handles = Vec::new();

        for id in 1..=(MAX_HTTP_STREAMS_PER_VIEW as u64) {
            let h = tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
            streams
                .register_test_stream(id, h.abort_handle(), tx.clone())
                .unwrap();
            handles.push(h);
        }
        assert_eq!(streams.active_count(), MAX_HTTP_STREAMS_PER_VIEW);

        // 9th stream is rejected with TooManyStreams before network/procfs I/O.
        let overflow_req = LoopbackHttpRequest {
            url: "http://127.0.0.1:9090/traffic".to_owned(),
            method: "GET".to_owned(),
            headers: Vec::new(),
            body: None,
        };
        assert_eq!(
            streams.open_stream(99, overflow_req, tx.clone()).await,
            Err(LoopbackVerifyError::TooManyStreams)
        );

        // Closing one stream aborts it and emits a Closed event.
        assert!(streams.close_stream(1));
        assert!(!streams.close_stream(1));
        let key = streams.active[&1].key;
        let closed_1 = rx.recv().await.unwrap();
        assert_eq!(
            closed_1,
            LoopbackStreamEvent::Closed { key, error: None }
        );

        // Dropping the manager aborts all remaining active streams cleanly.
        drop(streams);
        let mut closed_ids = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let LoopbackStreamEvent::Closed { key, error } = ev {
                assert_eq!(error, None);
                closed_ids.push(key.stream_id);
            }
        }
        closed_ids.sort_unstable();
        assert_eq!(closed_ids, (2..=(MAX_HTTP_STREAMS_PER_VIEW as u64)).collect::<Vec<_>>());

        for h in handles {
            let joined = h.await;
            assert!(joined.is_err(), "expected stream task to be aborted");
        }
    }

    #[tokio::test]
    async fn execute_oneshot_blocks_forbidden_targets_before_procfs() {
        for (url, expected) in [
            ("http://127.0.0.1:8887/", LoopbackVerifyError::ForbiddenPort),
            ("http://127.0.0.1:1337/auth/token", LoopbackVerifyError::ForbiddenPort),
            ("http://127.0.0.1:80/", LoopbackVerifyError::ForbiddenPort),
            ("http://example.com:9090/configs", LoopbackVerifyError::NonLoopbackHost),
            ("ws://127.0.0.1:9090/traffic", LoopbackVerifyError::InvalidUrl),
        ] {
            let req = LoopbackHttpRequest {
                url: url.to_owned(),
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: None,
            };
            assert_eq!(LoopbackHttpStreams::execute_oneshot(&req).await, Err(expected));
        }
    }

    #[cfg(unix)]
    #[test]
    fn procfs_accepts_uid0_mihomo_without_fd_and_deduplicates_dual_stack() {
        let root = tempfile::tempdir().unwrap();
        let proc = root.path();
        fs::create_dir_all(proc.join("net")).unwrap();
        fs::create_dir_all(proc.join("94405")).unwrap();

        // Dual-stack UID-0 listener on 0.0.0.0:9090 (0x2382) + [::]:9090; NO /proc/94405/fd!
        let tcp = "\
sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
0: 00000000:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 9001
";
        let tcp6 = "\
sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
0: 00000000000000000000000000000000:2382 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 9002
";
        fs::write(proc.join("net/tcp"), tcp).unwrap();
        fs::write(proc.join("net/tcp6"), tcp6).unwrap();

        fs::write(proc.join("94405/status"), "PPid:\t2095\nUid:\t0\t0\t0\t0\n").unwrap();
        fs::write(proc.join("94405/comm"), b"mihomo\n").unwrap();
        fs::write(
            proc.join("94405/cmdline"),
            b"/var/home/armada/homebrew/plugins/Decky Clash ARM64/bin/mihomo\0-d\0/tmp\0",
        )
        .unwrap();

        let target = parse_loopback_target("http://127.0.0.1:9090/traffic").unwrap();
        let verified = verify_loopback_listener_in_proc(
            proc,
            &target,
            1000,
            &LoopbackPolicy::AllowlistedRootDaemon {
                plugin_name: "Decky Clash ARM64".into(),
                port: 9090,
            },
        )
        .unwrap();
        assert_eq!(verified.pid, 94405);
        assert!(!verified.ipv6);

        // Non-allowlisted plugins (including Odin3 NPU Power) are strictly rejected.
        assert_eq!(
            verify_loopback_listener_in_proc(
                proc,
                &target,
                1000,
                &LoopbackPolicy::AllowlistedRootDaemon {
                    plugin_name: "Odin3 NPU Power".into(),
                    port: 9090,
                },
            ),
            Err(LoopbackVerifyError::WrongOwner)
        );
        assert_eq!(
            verify_loopback_listener_in_proc(
                proc,
                &target,
                1000,
                &LoopbackPolicy::UserApprovedDaemon { port: 9090 },
            ),
            Err(LoopbackVerifyError::AmbiguousListener)
        );

        // Unrelated root daemon (not mihomo/clash) is rejected even for Decky Clash ARM64.
        fs::write(proc.join("94405/comm"), b"sshd\n").unwrap();
        fs::write(proc.join("94405/cmdline"), b"/usr/sbin/sshd\0-D\0").unwrap();
        assert_eq!(
            verify_loopback_listener_in_proc(
                proc,
                &target,
                1000,
                &LoopbackPolicy::AllowlistedRootDaemon {
                    plugin_name: "Decky Clash ARM64".into(),
                    port: 9090,
                },
            ),
            Err(LoopbackVerifyError::WrongOwner)
        );
    }

    #[test]
    fn declared_service_cannot_be_reached_through_the_generic_proxy() {
        let absent = Path::new("/this-fixture-does-not-exist");
        for (plugin, url) in [
            ("Other", "ws://localhost:8887/"),
            ("Wine Cellar", "ws://localhost:8887/"),
            ("Wine Cellar", "ws://127.0.0.1:9090/"),
        ] {
            assert_eq!(verify_loopback_ws_in_proc(absent, plugin, url, 1000),
                Err(LoopbackVerifyError::ForbiddenPort));
        }
        assert!(declaration::allows_general_proxy("Other", 9090));
    }

    #[cfg(unix)]
    #[test]
    fn generalized_loopback_ws_validates_procfs_ownership_and_blocks_npu_and_port_1337() {
        let root = tempfile::tempdir().unwrap();
        let proc = root.path();
        fs::create_dir_all(proc.join("net")).unwrap();
        fs::create_dir_all(proc.join("94405")).unwrap();

        let tcp = "\
sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
0: 0100007F:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 9101
";
        fs::write(proc.join("net/tcp"), tcp).unwrap();
        fs::write(proc.join("94405/status"), "PPid:\t2095\nUid:\t0\t0\t0\t0\n").unwrap();
        fs::write(proc.join("94405/comm"), b"mihomo\n").unwrap();
        fs::write(
            proc.join("94405/cmdline"),
            b"/var/home/armada/homebrew/plugins/Decky Clash ARM64/bin/mihomo\0",
        )
        .unwrap();

        // Allowlisted Decky Clash ARM64 mihomo WS endpoint succeeds.
        let (target, listener, allow_root) =
            verify_loopback_ws_in_proc(proc, "Decky Clash ARM64", "ws://127.0.0.1:9090/traffic", 1000).unwrap();
        assert_eq!(target.port, 9090);
        assert_eq!(target.scheme, LoopbackScheme::Ws);
        assert_eq!(listener.pid, 94405);
        assert!(allow_root);

        // Odin3 NPU Power is unconditionally blocked.
        assert_eq!(
            verify_loopback_ws_in_proc(proc, "Odin3 NPU Power", "ws://127.0.0.1:9090/traffic", 1000),
            Err(LoopbackVerifyError::ForbiddenPort)
        );

        // Port 1337, privileged ports, external hosts, http://, fragments, and NPU paths are blocked.
        for bad in [
            "ws://127.0.0.1:1337/ws",
            "ws://localhost:80/ws",
            "ws://example.com:9090/traffic",
            "http://127.0.0.1:9090/traffic",
            "ws://127.0.0.1:9090/traffic#frag",
            "ws://127.0.0.1:9090/run/vela-npu/power/mode",
        ] {
            assert!(
                verify_loopback_ws_in_proc(proc, "Decky Clash ARM64", bad, 1000).is_err(),
                "must reject {bad}"
            );
        }
    }
}
