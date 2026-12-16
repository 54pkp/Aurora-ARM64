//! Host-controlled, procfs-verified loopback bridge for Decky plugins.
//!
//! Preserves the existing Wine Cellar WebSocket bridge manager while adding a
//! generalized, version- and hash-agnostic procfs-verified Loopback Service
//! Proxy so ANY Decky v3 plugin with a local loopback daemon (Wine Cellar
//! 0.1.7 / 0.1.8+, Clash Mihomo `:9090`, etc.) can be safely verified and
//! bridged without per-plugin version/hash hardcoding:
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

pub(super) use declaration::REVIEW_ID;
pub(super) use manager::{
    BridgeCommand, BridgeOutput, BridgeStatus, Prepared, prepare, start, verify_plugin_loopback,
};

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

#[allow(dead_code)]
const DECKY_LOADER_PORT: u16 = 1337;
#[allow(dead_code)]
const MIN_UNPRIVILEGED_PORT: u16 = 1024;
#[allow(dead_code)]
const MAX_TREE_DEPTH: usize = 32;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoopbackScheme {
    Http,
    Ws,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackTarget {
    pub scheme: LoopbackScheme,
    pub host: String,
    pub port: u16,
    pub path: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LoopbackPolicy {
    /// Listener must belong to a Loader-owned plugin subtree matching `plugin_name`
    /// via `DECKY_PLUGIN_NAME` or `DECKY_PLUGIN_DIR` (version- and hash-agnostic).
    PluginOwned { plugin_name: String },
    /// Listener is an explicitly user-approved local daemon (e.g. Clash Mihomo)
    /// owned by the current user on the declared loopback port.
    UserApprovedDaemon { port: u16 },
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VerifiedLoopbackListener {
    pub pid: u32,
    pub inode: u64,
    pub port: u16,
    pub ipv6: bool,
}

#[allow(dead_code)]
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
}

/// Shared `reqwest::Client` for generalized loopback HTTP proxy requests.
/// Always bypasses system proxies and disables redirects so loopback calls
/// never escape to external networks.
#[allow(dead_code)]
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

/// Parse and validate a loopback-only `http://` or `ws://` target URL.
#[allow(dead_code)]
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

#[allow(dead_code)]
struct ProcListenRow {
    ip: String,
    port: u16,
    uid: u32,
    inode: u64,
    ipv6: bool,
}

#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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
#[allow(dead_code)]
pub(super) fn verify_loopback_listener_in_proc(
    proc_root: &Path,
    target: &LoopbackTarget,
    expected_uid: u32,
    policy: &LoopbackPolicy,
) -> Result<VerifiedLoopbackListener, LoopbackVerifyError> {
    if let LoopbackPolicy::UserApprovedDaemon { port } = policy
        && *port != target.port
    {
        return Err(LoopbackVerifyError::ForbiddenPort);
    }

    let mut matching = Vec::new();
    for (rel, ipv6) in [("net/tcp", false), ("net/tcp6", true)] {
        match fs::read_to_string(proc_root.join(rel)) {
            Ok(table) => {
                for row in parse_proc_net_listen(&table, ipv6)? {
                    if row.port != target.port {
                        continue;
                    }
                    if !is_loopback_proc_ip(&row.ip, ipv6) {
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
    if matching.len() > 1 {
        return Err(LoopbackVerifyError::AmbiguousListener);
    }
    let listen = &matching[0];
    if listen.uid != expected_uid {
        return Err(LoopbackVerifyError::WrongOwner);
    }
    let pid = find_pid_for_inode(proc_root, listen.inode)?;
    let (_, proc_euid) = read_proc_status_ids(proc_root, pid)?;
    if proc_euid != expected_uid {
        return Err(LoopbackVerifyError::WrongOwner);
    }
    if let LoopbackPolicy::PluginOwned { plugin_name } = policy {
        verify_loader_plugin_subtree(proc_root, pid, plugin_name)?;
    }
    Ok(VerifiedLoopbackListener {
        pid,
        inode: listen.inode,
        port: listen.port,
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

/// Parse, validate, and procfs-verify a loopback target URL against `policy`.
/// Strictly blocks port `1337`, privileged ports `< 1024`, non-loopback hosts,
/// path traversal, and `/run/vela-npu/power/` paths.
pub(super) fn verify_loopback_target(
    raw_url: &str,
    policy: &LoopbackPolicy,
) -> Result<(LoopbackTarget, VerifiedLoopbackListener), LoopbackVerifyError> {
    let target = parse_loopback_target(raw_url)?;
    let listener = verify_loopback_listener(&target, policy)?;
    Ok((target, listener))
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
}
