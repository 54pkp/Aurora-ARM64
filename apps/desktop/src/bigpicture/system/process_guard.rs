//! P06c.04: Strict system-process protection guard for task termination and
//! cleanup actions.
//!
//! Ensures that neither native cleanup utilities nor Decky plugin RPCs can
//! ever target critical system or session services (`systemd`, `sway`,
//! `aurora`, `plugin_loader`, `sshd`, `NetworkManager`, `pipewire`,
//! `InputPlumber`, `vela-npu`, or the active game session root).

use serde_json::Value;

/// Reason a process termination or cleanup target was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProtectionReason {
    /// PID 0 (kernel/process group) or PID 1 (init/systemd).
    InvalidOrKernelPid,
    /// Aurora's own PID.
    CurrentProcess,
    /// Protected critical system or handheld session service.
    ProtectedSystemService(&'static str),
    /// Active game session root PID or a protected ancestor in its tree.
    ActiveGameSessionRoot,
    /// Missing, empty, or spoofed process identity (fail closed).
    UnverifiedProcess,
}

/// Outcome of evaluating a termination or cleanup candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminationVerdict {
    Allowed,
    Blocked(ProtectionReason),
}

impl TerminationVerdict {
    pub(crate) fn blocked_reason(self) -> Option<ProtectionReason> {
        match self {
            Self::Allowed => None,
            Self::Blocked(reason) => Some(reason),
        }
    }
}

/// Session-scoped process context used when evaluating termination targets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessContext {
    pub self_pid: u32,
    pub active_game_root_pid: Option<u32>,
    pub protected_ancestor_pids: Vec<u32>,
}

impl ProcessContext {
    pub(crate) fn current(active_game_root_pid: Option<u32>) -> Self {
        Self {
            self_pid: std::process::id(),
            active_game_root_pid: active_game_root_pid.filter(|&pid| pid > 1),
            protected_ancestor_pids: Vec::new(),
        }
    }
}

/// Metadata describing a candidate process for termination or cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessCandidate<'a> {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub comm: &'a str,
    pub exe_name: Option<&'a str>,
    pub cmdline: Option<&'a str>,
}

/// Normalize a process name, binary path, or systemd unit name to a lowercase
/// basename without `.service` suffix or leading/trailing NUL/whitespace.
fn normalize_process_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('\0').trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                )
        })
    {
        return None;
    }
    let first_arg = trimmed.split_whitespace().next().unwrap_or(trimmed);
    let basename = first_arg
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first_arg)
        .trim_matches(['"', '\'', '(', ')']);
    if basename.is_empty() {
        return None;
    }
    let lower = basename.to_ascii_lowercase();
    let stripped = lower.strip_suffix(".service").unwrap_or(&lower);
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_owned())
    }
}

/// Returns the canonical protected service label if `name` matches any
/// critical system or handheld session service that must never be terminated.
pub(crate) fn is_protected_process_name(name: &str) -> Option<&'static str> {
    let token = normalize_process_token(name)?;
    let t = token.as_str();
    if t == "systemd" || t.starts_with("systemd-") || t == "init" || t == "kthreadd" {
        return Some("systemd");
    }
    if matches!(t, "sway" | "swaybg" | "swayidle" | "swaylock" | "gamescope" | "gamescope-wl") {
        return Some("sway");
    }
    if t == "aurora" || t.starts_with("aurora-") || t.starts_with("aurora_") {
        return Some("aurora");
    }
    if matches!(t, "plugin_loader" | "pluginloader" | "decky" | "decky_loader" | "decky-loader") {
        return Some("plugin_loader");
    }
    if t == "sshd" || t.starts_with("sshd-") || t == "openssh-daemon" {
        return Some("sshd");
    }
    if matches!(t, "networkmanager" | "nm-applet" | "nm-dispatcher" | "wpa_supplicant" | "iwd") {
        return Some("NetworkManager");
    }
    if t == "pipewire" || t.starts_with("pipewire-") || t == "wireplumber" {
        return Some("pipewire");
    }
    if t == "inputplumber" || t == "input-plumber" || t == "input_plumber" {
        return Some("InputPlumber");
    }
    if t == "vela-npu" || t == "vela_npu" || t == "vela-npud" || t == "odin3-npu" {
        return Some("vela-npu");
    }
    if matches!(
        t,
        "dbus-daemon" | "dbus-broker" | "dbus-broker-launch" | "polkitd" | "seatd" | "udevd" | "elogind"
    ) {
        return Some("session_service");
    }
    None
}

/// Evaluate whether `candidate` may be targeted by a task-kill or cleanup
/// action. Fails closed on invalid PIDs, missing/spoofed names, Aurora itself,
/// critical system/session services, and the active game session root.
pub(crate) fn check_termination_target(
    candidate: &ProcessCandidate<'_>,
    ctx: &ProcessContext,
) -> TerminationVerdict {
    if candidate.pid <= 1 {
        return TerminationVerdict::Blocked(ProtectionReason::InvalidOrKernelPid);
    }
    if ctx.self_pid > 1 && candidate.pid == ctx.self_pid {
        return TerminationVerdict::Blocked(ProtectionReason::CurrentProcess);
    }
    if ctx.active_game_root_pid == Some(candidate.pid)
        || ctx.protected_ancestor_pids.contains(&candidate.pid)
    {
        return TerminationVerdict::Blocked(ProtectionReason::ActiveGameSessionRoot);
    }
    if candidate.ppid == Some(candidate.pid) || normalize_process_token(candidate.comm).is_none() {
        return TerminationVerdict::Blocked(ProtectionReason::UnverifiedProcess);
    }
    if let Some(service) = is_protected_process_name(candidate.comm) {
        return TerminationVerdict::Blocked(ProtectionReason::ProtectedSystemService(service));
    }
    if let Some(exe) = candidate.exe_name {
        if normalize_process_token(exe).is_none() {
            return TerminationVerdict::Blocked(ProtectionReason::UnverifiedProcess);
        }
        if let Some(service) = is_protected_process_name(exe) {
            return TerminationVerdict::Blocked(ProtectionReason::ProtectedSystemService(service));
        }
    }
    if let Some(cmdline) = candidate.cmdline {
        for part in cmdline.split(|c: char| c.is_whitespace() || c == '\0').take(8) {
            if part.is_empty() {
                continue;
            }
            if let Some(service) = is_protected_process_name(part) {
                return TerminationVerdict::Blocked(ProtectionReason::ProtectedSystemService(service));
            }
        }
    }
    TerminationVerdict::Allowed
}

/// Returns `true` if a Decky plugin RPC method name indicates a process
/// termination, signal, or task cleanup action.
pub(crate) fn is_termination_rpc_method(method: &str) -> bool {
    let lower = method.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Task cleanup is not a read even when supplied with an empty or opaque selector.
    let has_kill_verb = [
        "kill",
        "terminate",
        "pkill",
        "killall",
        "send_signal",
        "sigkill",
        "sigterm",
        "force_stop",
        "stop_process",
        "close_process",
        "cleanup_process",
        "clean_process",
        "reap_process",
        "end_task",
        "stop_task",
        "clean_task",
        "cleanup_task",
        "clean_up",
        "cleanup",
        "clean_memory",
        "signal_process",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    if !has_kill_verb {
        return false;
    }
    // A getter-looking prefix is not a capability check. Only known, exact
    // status queries are exempt; arbitrary cleanup aliases still fail closed.
    !matches!(lower.as_str(), "get_kill_switch_state" | "get_cleanup_status" | "get_last_cleanup")
}

fn inspect_pid_value(pid: i64, ctx: &ProcessContext) -> Option<ProtectionReason> {
    let Ok(pid) = u32::try_from(pid) else {
        return Some(ProtectionReason::InvalidOrKernelPid);
    };
    // RPC names and metadata are renderer-controlled. Even a valid-looking
    // PID is not a verified, lifetime-pinned process handle. Use the same
    // policy as native targets but never supply a made-up process identity.
    let candidate = ProcessCandidate { pid, ppid: None, comm: "", exe_name: None, cmdline: None };
    check_termination_target(&candidate, ctx).blocked_reason()
}

fn inspect_rpc_arg(value: &Value, key_hint: Option<&str>, ctx: &ProcessContext) -> Option<ProtectionReason> {
    match value {
        Value::Number(n) => {
            if let Some(pid) = n.as_i64() {
                let is_signal_field = key_hint
                    .is_some_and(|k| matches!(k.to_ascii_lowercase().as_str(), "signal" | "sig" | "signum"));
                if !is_signal_field {
                    return inspect_pid_value(pid, ctx);
                }
            }
            None
        }
        Value::String(s) => {
            if normalize_process_token(s).is_none() {
                return Some(ProtectionReason::UnverifiedProcess);
            }
            if let Ok(pid) = s.trim().parse::<i64>() {
                let is_signal_field = key_hint
                    .is_some_and(|k| matches!(k.to_ascii_lowercase().as_str(), "signal" | "sig" | "signum"));
                if !is_signal_field
                    && let Some(reason) = inspect_pid_value(pid, ctx)
                {
                    return Some(reason);
                }
            }
            if let Some(service) = is_protected_process_name(s) {
                return Some(ProtectionReason::ProtectedSystemService(service));
            }
            for part in s.split_whitespace().take(8) {
                if let Some(service) = is_protected_process_name(part) {
                    return Some(ProtectionReason::ProtectedSystemService(service));
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| inspect_rpc_arg(item, key_hint, ctx)),
        Value::Object(map) => map
            .iter()
            .find_map(|(k, v)| inspect_rpc_arg(v, Some(k), ctx)),
        _ => None,
    }
}

/// P06c.04: Check whether a Decky plugin RPC call attempts to terminate or
/// clean up a protected system/session process or the active game session root.
pub(crate) fn is_protected_termination_rpc(
    method: &str,
    args: &[Value],
    ctx: &ProcessContext,
) -> Option<ProtectionReason> {
    if !is_termination_rpc_method(method) {
        return None;
    }
    if args.is_empty() {
        return Some(ProtectionReason::UnverifiedProcess);
    }
    // The Loader accepts selectors, not identity-pinned handles. Do not let
    // otherwise-unrecognized text, nested objects or a recycled PID fall
    // through to a confirmed (or previously trusted) destructive operation.
    args.iter().find_map(|arg| inspect_rpc_arg(arg, None, ctx))
        .or(Some(ProtectionReason::UnverifiedProcess))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx() -> ProcessContext {
        ProcessContext {
            self_pid: 4200,
            active_game_root_pid: Some(9001),
            protected_ancestor_pids: vec![8999, 9000],
        }
    }

    #[test]
    fn p06c_04_blocks_all_critical_system_and_session_services() {
        let context = ctx();
        let protected = [
            ("systemd", "systemd"),
            ("systemd-journald", "systemd"),
            ("sway", "sway"),
            ("gamescope", "sway"),
            ("aurora", "aurora"),
            ("aurora-desktop", "aurora"),
            ("plugin_loader", "plugin_loader"),
            ("PluginLoader", "plugin_loader"),
            ("sshd", "sshd"),
            ("NetworkManager", "NetworkManager"),
            ("pipewire", "pipewire"),
            ("pipewire-pulse", "pipewire"),
            ("wireplumber", "pipewire"),
            ("InputPlumber", "InputPlumber"),
            ("vela-npu", "vela-npu"),
            ("vela_npu", "vela-npu"),
        ];
        for (comm, expected_group) in protected {
            let candidate = ProcessCandidate {
                pid: 5500,
                ppid: Some(1),
                comm,
                exe_name: None,
                cmdline: None,
            };
            assert_eq!(
                check_termination_target(&candidate, &context),
                TerminationVerdict::Blocked(ProtectionReason::ProtectedSystemService(expected_group)),
                "expected {comm} to be protected under {expected_group}"
            );
        }
    }

    #[test]
    fn p06c_04_blocks_kernel_init_self_and_active_game_session_root() {
        let context = ctx();
        for (pid, expected) in [
            (0, ProtectionReason::InvalidOrKernelPid),
            (1, ProtectionReason::InvalidOrKernelPid),
            (4200, ProtectionReason::CurrentProcess),
            (9001, ProtectionReason::ActiveGameSessionRoot),
            (8999, ProtectionReason::ActiveGameSessionRoot),
        ] {
            let candidate = ProcessCandidate {
                pid,
                ppid: Some(1),
                comm: "ordinary-worker",
                exe_name: None,
                cmdline: None,
            };
            assert_eq!(
                check_termination_target(&candidate, &context),
                TerminationVerdict::Blocked(expected)
            );
        }
    }

    #[test]
    fn p06c_04_blocks_cmdline_and_exe_disguised_protected_services_and_allows_user_apps() {
        let context = ctx();
        let disguised = ProcessCandidate {
            pid: 7777,
            ppid: Some(1),
            comm: "python3",
            exe_name: Some("/usr/bin/python3"),
            cmdline: Some("/usr/bin/python3 /home/deck/homebrew/services/PluginLoader --port 1337"),
        };
        assert_eq!(
            check_termination_target(&disguised, &context),
            TerminationVerdict::Blocked(ProtectionReason::ProtectedSystemService("plugin_loader"))
        );

        let spoofed = ProcessCandidate {
            pid: 7778,
            ppid: Some(1),
            comm: "\u{202e}harmless",
            exe_name: None,
            cmdline: None,
        };
        assert_eq!(
            check_termination_target(&spoofed, &context),
            TerminationVerdict::Blocked(ProtectionReason::UnverifiedProcess)
        );

        let user_app = ProcessCandidate {
            pid: 12345,
            ppid: Some(9001),
            comm: "shader-compiler",
            exe_name: Some("/tmp/shader-compiler"),
            cmdline: Some("/tmp/shader-compiler --jobs 4"),
        };
        assert_eq!(check_termination_target(&user_app, &context), TerminationVerdict::Allowed);
    }

    #[test]
    fn p06c_04_rpc_guard_blocks_protected_and_unverified_targets() {
        let context = ctx();
        assert_eq!(
            is_protected_termination_rpc("kill_process", &[json!("systemd")], &context),
            Some(ProtectionReason::ProtectedSystemService("systemd"))
        );
        assert_eq!(
            is_protected_termination_rpc("terminate_process", &[json!({"name": "NetworkManager"})], &context),
            Some(ProtectionReason::ProtectedSystemService("NetworkManager"))
        );
        assert_eq!(
            is_protected_termination_rpc("kill_pid", &[json!(9001)], &context),
            Some(ProtectionReason::ActiveGameSessionRoot)
        );
        assert_eq!(
            is_protected_termination_rpc("send_signal", &[json!({"pid": 1, "signal": 9})], &context),
            Some(ProtectionReason::InvalidOrKernelPid)
        );
        assert_eq!(
            is_protected_termination_rpc("cleanup_processes", &[json!(["vela-npu", "InputPlumber"])], &context),
            Some(ProtectionReason::ProtectedSystemService("vela-npu"))
        );
        assert_eq!(
            is_protected_termination_rpc("kill_process", &[], &context),
            Some(ProtectionReason::UnverifiedProcess)
        );
        // Unknown PIDs and untrusted names are never proof of ownership.
        assert_eq!(
            is_protected_termination_rpc("send_signal", &[json!({"pid": 22222, "signal": 15})], &context),
            Some(ProtectionReason::UnverifiedProcess)
        );
        for method in ["end_task", "stop_task", "cleanup_tasks", "get_cleanup_process", "kill_all_tasks"] {
            assert_eq!(
                is_protected_termination_rpc(method, &[json!({"name": "an unverified worker"})], &context),
                Some(ProtectionReason::UnverifiedProcess),
            );
        }
        assert_eq!(is_protected_termination_rpc("get_cleanup_status", &[], &context), None);
        // Non-termination methods are unaffected.
        assert_eq!(
            is_protected_termination_rpc("get_service_status", &[json!("systemd")], &context),
            None
        );
    }
}
