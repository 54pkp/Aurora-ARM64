//! The Linux ARM64 workflow publishes archives, not desktop installers.
//! This module replaces the release updater at compile time on this target.

use egui::Ui;
use i18n::t;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use ui::{Theme, widgets as w};

const REPOSITORY: &str = "54pkp/Aurora-ARM64";
const BRANCH: &str = "codex/linux-arm64";
const ARCHIVE: &str = "Aurora-Linux-aarch64.tar.gz";
const WORKFLOW: &str = "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64";
const WORKFLOW_URL: &str = "github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml";

// Build labels only. They do not authenticate an archive, attest to a CI
// run, or authorize an update. The repository label identifies the source,
// not whether it was built on the mainline or a validated candidate branch.
//
// Normalize at const evaluation, not at runtime. Only this small value and
// the short SHA are retained by product display; the workflow reference and
// volatile run/attempt counters are not inputs to the executable's UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildOrigin {
    Repository([u8; 12]),
    Local,
    Unknown,
}

const CANDIDATE_WORKFLOW_PREFIX: &[u8] =
    b"54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-m";

const fn matches_bytes(input: &[u8], start: usize, expected: &[u8]) -> bool {
    if start > input.len() || expected.len() > input.len() - start {
        return false;
    }
    let mut i = 0;
    while i < expected.len() {
        if input[start + i] != expected[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn exact_bytes(input: &[u8], expected: &[u8]) -> bool {
    input.len() == expected.len() && matches_bytes(input, 0, expected)
}

// Canonical positive ASCII decimal; no sign, leading zero, whitespace,
// overflowing integer or ignored tail. The caller consumes the delimiter.
const fn positive_decimal(input: &[u8], mut cursor: usize) -> Option<(usize, u64)> {
    if cursor >= input.len() || input[cursor] < b'1' || input[cursor] > b'9' {
        return None;
    }
    let mut value = 0u64;
    while cursor < input.len() && input[cursor] >= b'0' && input[cursor] <= b'9' {
        let Some(tenfold) = value.checked_mul(10) else { return None; };
        let Some(next) = tenfold.checked_add((input[cursor] - b'0') as u64) else {
            return None;
        };
        value = next;
        cursor += 1;
    }
    Some((cursor, value))
}

// This is a display-only SHA check, separate from the existing release
// manifest validation/authorization path.
const fn display_sha_valid(sha: &[u8]) -> bool {
    if sha.len() != 40 {
        return false;
    }
    let mut i = 0;
    let mut nonzero = false;
    while i < sha.len() {
        let b = sha[i];
        if !((b >= b'0' && b <= b'9') || (b >= b'a' && b <= b'f')) {
            return false;
        }
        nonzero = nonzero || b != b'0';
        i += 1;
    }
    nonzero
}

// The actual integration convention is m<positive number>[a-z]*-w<positive
// decimal wave>-<the first 8 digits of this exact SHA>. Experimental names,
// other workflows/refs, partial matches, and trailing characters stay unknown.
const fn candidate_workflow(workflow: &[u8], sha: &[u8]) -> bool {
    if !matches_bytes(workflow, 0, CANDIDATE_WORKFLOW_PREFIX) {
        return false;
    }
    let Some((mut cursor, _)) = positive_decimal(workflow, CANDIDATE_WORKFLOW_PREFIX.len()) else {
        return false;
    };
    while cursor < workflow.len() && workflow[cursor] >= b'a' && workflow[cursor] <= b'z' {
        cursor += 1;
    }
    if !matches_bytes(workflow, cursor, b"-w") {
        return false;
    }
    let Some((cursor, wave)) = positive_decimal(workflow, cursor + 2) else {
        return false;
    };
    if wave < 52 || workflow.len() - cursor != 9 || workflow[cursor] != b'-' || sha.len() != 40 {
        return false;
    }
    let mut i = 0;
    while i < 8 {
        if workflow[cursor + 1 + i] != sha[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn build_origin(
    repository: Option<&str>,
    workflow: Option<&str>,
    sha: Option<&str>,
) -> BuildOrigin {
    match (repository, workflow, sha) {
        (None, None, None) => BuildOrigin::Local,
        (Some(repo), Some(reference), Some(revision)) => {
            let revision = revision.as_bytes();
            if !exact_bytes(repo.as_bytes(), REPOSITORY.as_bytes()) || !display_sha_valid(revision) {
                return BuildOrigin::Unknown;
            }
            let reference = reference.as_bytes();
            if !exact_bytes(reference, WORKFLOW.as_bytes()) && !candidate_workflow(reference, revision) {
                return BuildOrigin::Unknown;
            }
            let mut short = [0; 12];
            let mut i = 0;
            while i < short.len() {
                short[i] = revision[i];
                i += 1;
            }
            BuildOrigin::Repository(short)
        }
        _ => BuildOrigin::Unknown,
    }
}

// No reference to workflow/run metadata escapes the const expression. The
// two approved ref forms yield identical values for an identical source SHA.
const COMPILED_ORIGIN: BuildOrigin = build_origin(
    option_env!("GITHUB_REPOSITORY"),
    option_env!("GITHUB_WORKFLOW_REF"),
    option_env!("GITHUB_SHA"),
);

fn details_for(version: &str, origin: BuildOrigin) -> [(String, String); 3] {
    let (source, build) = match origin {
        BuildOrigin::Repository(short) => {
            // Only validated lowercase hexadecimal ASCII is constructed here.
            let short = std::str::from_utf8(&short).expect("validated build revision");
            (REPOSITORY, format!("{version} · {short}"))
        }
        BuildOrigin::Local => (t!("Local build"), version.to_owned()),
        BuildOrigin::Unknown => (t!("Unknown"), version.to_owned()),
    };
    [
        (format!("{} · Linux ARM64", t!("Aurora version")), build),
        (t!("Build source").into(), source.to_owned()),
        (t!("Updates").into(), t!("Manual updates only").into()),
    ]
}

// Independently provisioned trust anchors; this is a source contract, not
// evidence that the provider exists or that an update is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedChannelOwner { Os, Aurora }

pub(crate) struct ManagedReaderConfig {
    pub(crate) public_key: &'static str,
    pub(crate) snapshot: &'static str,
    pub(crate) domain: &'static str,
}

pub(crate) const fn managed_reader_config(owner: ManagedChannelOwner) -> ManagedReaderConfig {
    match owner {
        ManagedChannelOwner::Os => ManagedReaderConfig {
            public_key: "/etc/aurora/update-readers/os.pub",
            snapshot: "/run/aurora-managed-updates/readback.json",
            domain: "aurora-managed-os-v1",
        },
        ManagedChannelOwner::Aurora => ManagedReaderConfig {
            public_key: "/etc/aurora/update-readers/publisher.pub",
            snapshot: "/var/lib/aurora-release-catalog/verified-release.json",
            domain: "aurora-publisher-release-v1",
        },
    }
}

fn client_manual_rows() -> [(&'static str, &'static str); 4] {
    [
        ("GitHub Actions", REPOSITORY),
        ("Linux ARM64", BRANCH),
        (t!("Base client archive"), ARCHIVE),
        (t!("Pending client update"), t!("Manual updates only")),
    ]
}

fn system_driver_row() -> (&'static str, &'static str) {
    (
        t!("System and driver updates"),
        t!("Managed separately by the OS; Aurora never installs or reboots"),
    )
}

pub fn manual_check() -> [(&'static str, &'static str); 5] {
    let [repo, branch, archive, pending] = client_manual_rows();
    [repo, branch, archive, pending, system_driver_row()]
}

pub fn details() -> [(String, String); 3] {
    details_for(env!("CARGO_PKG_VERSION"), COMPILED_ORIGIN)
}

pub fn about() -> extensions::Action {
    extensions::Action::Navigate {
        page: "settings".into(),
        arg: Some("about".into()),
    }
}

// Leave any desktop updater.json, queued installer and preferences untouched.
// Never auto-download, auto-replace, auto-reboot, or switch sessions.
pub const fn apply_pending_on_start() -> bool {
    false
}

/// Read-only invariant for the Odin 3 ARM64 manual updater: never applies
/// pending installers or mutates system files automatically.
#[cfg(test)]
pub const fn is_read_only_manual_updater() -> bool {
    !apply_pending_on_start()
}

/// Combined read-only diagnostic rows (`details()` + `manual_check()`) for
/// `Settings -> System` diagnostics without performing any network or disk I/O.
pub fn diagnostic_rows() -> Vec<(String, String)> {
    let mut rows = Vec::with_capacity(8);
    rows.extend(details());
    rows.extend(
        manual_check()
            .into_iter()
            .map(|(label, value)| (label.to_owned(), value.to_owned())),
    );
    rows
}

pub fn tick(_: &mut crate::app::SteamApp, _: &egui::Context) {}

/// Read-only ARM64 release manifest schema (e.g. from cached manifest check).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub commit_sha: Option<String>,
    pub archive_name: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
}

/// Result of comparing the running ARM64 build against a release manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckStatus {
    UpToDate,
    UpdateAvailable {
        latest_version: String,
        commit_short: Option<String>,
    },
    InvalidManifest,
}

fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches('v');
    let core = clean.split('-').next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn is_valid_hex_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && sha.bytes().any(|b| b != b'0')
}

/// Strictly read-only ARM64 release manifest validator & version comparator.
/// Never downloads, modifies, or applies any binary or system file.
pub fn parse_and_compare_release_manifest(
    current_version: &str,
    current_sha: Option<&str>,
    raw_json: &str,
) -> UpdateCheckStatus {
    let Ok(manifest) = serde_json::from_str::<ReleaseManifest>(raw_json) else {
        return UpdateCheckStatus::InvalidManifest;
    };
    // An optional archive digest may be absent on older metadata, but a
    // malformed one must never advertise a usable candidate.
    if manifest.archive_name.trim() != ARCHIVE || manifest.sha256.as_deref().is_some_and(|hex| {
        hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) || hex.bytes().all(|b| b == b'0')
    }) {
        return UpdateCheckStatus::InvalidManifest;
    }
    let Some(latest_ver) = parse_semver_triple(&manifest.version) else {
        return UpdateCheckStatus::InvalidManifest;
    };
    let Some(cur_ver) = parse_semver_triple(current_version) else {
        return UpdateCheckStatus::InvalidManifest;
    };
    let commit_short = manifest
        .commit_sha
        .as_deref()
        .filter(|s| is_valid_hex_sha(s))
        .map(|s| s[..12].to_owned());

    if latest_ver > cur_ver {
        return UpdateCheckStatus::UpdateAvailable {
            latest_version: manifest.version.trim().to_owned(),
            commit_short,
        };
    }
    if latest_ver == cur_ver
        && let (Some(cur_sha), Some(latest_sha)) = (
            current_sha.filter(|s| is_valid_hex_sha(s)),
            manifest.commit_sha.as_deref().filter(|s| is_valid_hex_sha(s)),
        )
        && cur_sha != latest_sha
    {
        return UpdateCheckStatus::UpdateAvailable {
            latest_version: manifest.version.trim().to_owned(),
            commit_short,
        };
    }
    UpdateCheckStatus::UpToDate
}

/// Read-only verification of sibling `aurora.prev` A/B rollback readiness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RollbackReadiness {
    pub available: bool,
    pub prev_path: Option<String>,
    pub size_bytes: Option<u64>,
}

pub fn probe_rollback_readiness(current_exe: &Path) -> RollbackReadiness {
    let Some(parent) = current_exe.parent() else {
        return RollbackReadiness {
            available: false,
            prev_path: None,
            size_bytes: None,
        };
    };
    let mut candidates = vec![parent.join("aurora.prev")];
    if let Some(name) = current_exe.file_name().and_then(|n| n.to_str()) {
        let sibling = parent.join(format!("{name}.prev"));
        if !candidates.contains(&sibling) {
            candidates.push(sibling);
        }
    }
    for cand in candidates {
        if let Ok(meta) = std::fs::symlink_metadata(&cand)
            && !meta.file_type().is_symlink()
            && meta.is_file()
            && meta.len() > 0
        {
            return RollbackReadiness {
                available: true,
                prev_path: Some(redact_diagnostic_text(&cand.display().to_string())),
                size_bytes: Some(meta.len()),
            };
        }
    }
    RollbackReadiness {
        available: false,
        prev_path: None,
        size_bytes: None,
    }
}

fn redact_steam_ids(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 17 <= bytes.len()
            && &bytes[i..i + 7] == b"7656119"
            && bytes[i + 7..i + 17].iter().all(u8::is_ascii_digit)
        {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = i + 17 < bytes.len() && bytes[i + 17].is_ascii_digit();
            if !prev_digit && !next_digit {
                out.push_str("<REDACTED_STEAMID>");
                i += 17;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_home_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("/home/") {
        out.push_str(&rest[..idx + 6]);
        let after = &rest[idx + 6..];
        let user_len = after
            .find(|c: char| matches!(c, '/' | ' ' | '\t' | '\n' | '\r' | '"' | '\'' | ':' | ',' | ')'))
            .unwrap_or(after.len());
        if user_len > 0 {
            out.push_str("<REDACTED_USER>");
            rest = &after[user_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_sensitive_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    const SENSITIVE_KEYS: &[&str] = &[
        "802-11-wireless-security.psk",
        "access_token",
        "refresh_token",
        "session_token",
        "auth_token",
        "authorization",
        "password",
        "passwd",
        "secret",
        "cookie",
        "token",
        "psk",
    ];
    if lower.contains("bearer ") || line.contains("eyJ") {
        // A bearer/JWT marker can be embedded in a quoted field or attached
        // to a key, not a whitespace-delimited token. For those lines, do
        // not attempt a partial reconstruction that could retain the value.
        return "<REDACTED_TOKEN>".to_owned();
    }
    redact_sensitive_kv(line, SENSITIVE_KEYS)
}

fn redact_sensitive_kv(line: &str, keys: &[&str]) -> String {
    let lower = line.to_ascii_lowercase();
    // Redact from the earliest sensitive assignment, not the first key in
    // priority order: a later password must not leave an earlier cookie.
    let earliest = keys.iter().filter_map(|key| {
        let pos = lower.find(key)?;
        let after_key = &line[pos + key.len()..];
        let sep_idx = after_key.find(['=', ':'])?;
        Some(pos + key.len() + sep_idx + 1)
    }).min();
    match earliest {
        Some(prefix_end) => format!("{} <REDACTED>", line[..prefix_end].trim_end()),
        None => line.to_owned(),
    }
}

/// Redact SteamID64s, OAuth/JWT/Bearer tokens, Wi-Fi PSKs, passwords, cookies,
/// and `/home/<user>` paths from diagnostic output before exporting.
pub fn redact_diagnostic_text(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let step1 = redact_sensitive_line(line);
        let step2 = redact_steam_ids(&step1);
        let step3 = redact_home_paths(&step2);
        lines.push(step3);
    }
    let mut joined = lines.join("\n");
    if raw.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn read_drm_outputs_readonly() -> String {
    let mut lines = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        let mut names: Vec<PathBuf> = Vec::new();
        for entry in entries.take(DIAG_DIR_ENTRIES + 1) {
            if names.len() >= DIAG_DIR_ENTRIES {
                return DiagFailure::OutputLimit.safe_status().into();
            }
            let Ok(entry) = entry else { return DiagFailure::Io.safe_status().into(); };
            names.push(entry.path());
        }
        names.sort();
        for path in names {
            let status_path = path.join("status");
            if let Ok(status) = read_small_diagnostic_text(&status_path, DIAG_SYSFS_LIMIT) {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");
                let enabled = read_small_diagnostic_text(&path.join("enabled"), DIAG_SYSFS_LIMIT)
                    .unwrap_or_else(|_| "unknown".into());
                lines.push(format!(
                    "{name}: status={} enabled={}",
                    status.trim(),
                    enabled.trim()
                ));
            }
        }
    }
    if lines.is_empty() {
        "no DRM connectors readable\n".to_owned()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn read_decky_inventory_readonly() -> String {
    let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) else {
        return "HOME unset\n".to_owned();
    };
    let plugins_dir = PathBuf::from(home).join("homebrew").join("plugins");
    let Ok(entries) = std::fs::read_dir(&plugins_dir) else {
        return "no Decky plugins directory found\n".to_owned();
    };
    let mut names: Vec<String> = Vec::new();
    for (index, entry) in entries.take(DIAG_DIR_ENTRIES + 1).enumerate() {
        if index >= DIAG_DIR_ENTRIES { return DiagFailure::OutputLimit.safe_status().into(); }
        let Ok(entry) = entry else { return DiagFailure::Io.safe_status().into(); };
        if entry.path().is_dir() {
            let Ok(name) = entry.file_name().into_string() else { return DiagFailure::Redaction.safe_status().into(); };
            names.push(name);
        }
    }
    names.sort();
    if names.is_empty() {
        "no Decky plugins installed\n".to_owned()
    } else {
        format!("{}\n", names.join("\n"))
    }
}

const DIAG_DIR_ENTRIES: usize = 128;
const DIAG_SYSFS_LIMIT: usize = 4096;
const DIAG_SECTION_LIMIT: usize = 1024 * 1024;
const DIAG_STDERR_LIMIT: usize = 256 * 1024;
const DIAG_ARCHIVE_LIMIT: usize = 16 * 1024 * 1024;
const DIAG_COLLECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const DIAG_ARCHIVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

mod bounded_diag {
    use std::io::{self, Read};
    use std::process::Command;
    use std::time::Duration;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Failure {
        Unavailable,
        Timeout,
        OutputLimit,
        Io,
        Exit,
        Reap,
        Redaction,
    }

    impl Failure {
        pub(super) fn safe_status(self) -> &'static str {
            match self {
                Self::Unavailable => "diagnostic command unavailable\n",
                Self::Timeout => "diagnostic command timed out\n",
                Self::OutputLimit => "diagnostic output exceeded the limit\n",
                Self::Io => "diagnostic command I/O failed\n",
                Self::Exit => "diagnostic command failed\n",
                Self::Reap => "diagnostic command could not be reaped within the cleanup deadline\n",
                Self::Redaction => "diagnostic output could not be safely redacted\n",
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(super) enum Stream { Out, Err }

    // The transport must return WouldBlock, not wait for a writer to emit
    // more bytes. Tests inject this exact pump with no real process or I/O.
    pub(super) trait Process {
        fn read(&mut self, stream: Stream, buf: &mut [u8]) -> io::Result<usize>;
        fn exited(&mut self) -> io::Result<bool>;
        fn retire(&mut self) -> Result<bool, Failure>;
    }

    fn drain(
        process: &mut impl Process,
        limit: [usize; 2],
        timeout: Duration,
        mut elapsed: impl FnMut() -> Duration,
        mut idle: impl FnMut(),
    ) -> Result<Vec<u8>, Failure> {
        let mut count = [0usize; 2];
        let mut eof = [false; 2];
        let mut bytes = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            if elapsed() >= timeout { return Err(Failure::Timeout); }
            let mut progress = false;
            for (idx, stream) in [Stream::Out, Stream::Err].into_iter().enumerate() {
                if eof[idx] { continue; }
                match process.read(stream, &mut buf) {
                    Ok(0) => { eof[idx] = true; progress = true; }
                    Ok(n) => {
                        count[idx] = count[idx].checked_add(n).ok_or(Failure::OutputLimit)?;
                        if n > buf.len() || count[idx] > limit[idx] { return Err(Failure::OutputLimit); }
                        // Drain stderr equally and count it, but never retain
                        // raw diagnostics from a failed command.
                        if idx == 0 { bytes.extend_from_slice(&buf[..n]); }
                        progress = true;
                    }
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                    Err(_) => return Err(Failure::Io),
                }
            }
            let exited = process.exited().map_err(|_| Failure::Io)?;
            if elapsed() >= timeout { return Err(Failure::Timeout); }
            if eof == [true, true] && exited { return Ok(bytes); }
            // One chunk per stream per turn, so a saturated stdout cannot
            // starve stderr, timeout, or the leader-exit check.
            if !progress { idle(); }
        }
    }

    pub(super) fn collect(
        process: &mut impl Process,
        limit: [usize; 2],
        timeout: Duration,
        elapsed: impl FnMut() -> Duration,
        idle: impl FnMut(),
    ) -> Result<Vec<u8>, Failure> {
        // Retire the owned process on *every* path, including failed read,
        // output cap, direct exit with an inherited pipe, and deadline.
        let drained = drain(process, limit, timeout, elapsed, idle);
        let success = process.retire()?;
        match (drained, success) {
            (Ok(bytes), true) => Ok(bytes),
            (Ok(_), false) => Err(Failure::Exit),
            (Err(failure), _) => Err(failure),
        }
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use super::*;
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        use std::process::{Child, ChildStderr, ChildStdout, Stdio};
        use std::time::Instant;

        const REAP_GRACE: Duration = Duration::from_secs(1);

        struct OwnedProcess {
            child: Option<Child>,
            stdout: Option<ChildStdout>,
            stderr: Option<ChildStderr>,
            lost: bool,
        }

        fn nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                Err(io::Error::last_os_error())
            } else { Ok(()) }
        }

        impl OwnedProcess {
            fn spawn(cmd: &mut Command) -> Result<Self, Failure> {
                // No shell, and a private process group owned by this exact
                // spawn. In particular tar's compression helper is in it.
                cmd.process_group(0).stdin(Stdio::null())
                    .stdout(Stdio::piped()).stderr(Stdio::piped());
                let mut child = cmd.spawn().map_err(|_| Failure::Unavailable)?;
                let stdout = child.stdout.take();
                let stderr = child.stderr.take();
                let mut owned = Self { child: Some(child), stdout, stderr, lost: false };
                let setup = (|| -> Result<(), Failure> {
                    let stdout = owned.stdout.as_ref().ok_or(Failure::Io)?;
                    let stderr = owned.stderr.as_ref().ok_or(Failure::Io)?;
                    nonblocking(stdout.as_raw_fd()).map_err(|_| Failure::Io)?;
                    nonblocking(stderr.as_raw_fd()).map_err(|_| Failure::Io)?;
                    Ok(())
                })();
                if let Err(failure) = setup {
                    // Even a setup failure must propagate uncertain cleanup;
                    // Drop alone could hide a failed reap and allow publish.
                    owned.retire()?;
                    return Err(failure);
                }
                Ok(owned)
            }

            fn defer_reap(mut child: Child) {
                // A kernel-blocked process may not exit promptly even after
                // SIGKILL. Transfer the Child handle for reap-only waiting;
                // never reuse its numeric PID or prolong the caller deadline.
                let _ = std::thread::Builder::new().name("aurora-diag-reap".into()).spawn(move || {
                    loop {
                        match child.wait() {
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            _ => break,
                        }
                    }
                });
            }
        }

        impl Process for OwnedProcess {
            fn read(&mut self, stream: Stream, buf: &mut [u8]) -> io::Result<usize> {
                let missing = || io::Error::new(io::ErrorKind::BrokenPipe, "missing diagnostic pipe");
                match stream {
                    Stream::Out => self.stdout.as_mut().ok_or_else(missing)?.read(buf),
                    Stream::Err => self.stderr.as_mut().ok_or_else(missing)?.read(buf),
                }
            }

            fn exited(&mut self) -> io::Result<bool> {
                let child = self.child.as_ref().ok_or_else(|| io::Error::other("missing diagnostic child"))?;
                // Observe but do not reap. The leader PID remains reserved
                // while its private group is still addressed during retire.
                let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                let rc = unsafe { libc::waitid(libc::P_PID, child.id(), info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::ECHILD) { self.lost = true; }
                    if err.kind() == io::ErrorKind::Interrupted { return Ok(false); }
                    return Err(err);
                }
                Ok(unsafe { info.assume_init().si_pid() } != 0)
            }

            fn retire(&mut self) -> Result<bool, Failure> {
                // Perform the non-reaping identity check even on early setup
                // or pipe-read failure. ECHILD retires numeric group authority.
                if self.child.is_some() && !self.lost { let _ = self.exited(); }
                // Close our own pipe handles before terminating any helper.
                self.stdout.take();
                self.stderr.take();
                let Some(mut child) = self.child.take() else { return Err(Failure::Reap); };
                if self.lost {
                    // waitid reported ECHILD: the numeric PID/group is no
                    // longer pinned. Never signal an unrelated process.
                    return Err(Failure::Reap);
                }
                let pid = child.id() as libc::pid_t;
                if pid > 0 { unsafe { libc::killpg(pid, libc::SIGKILL); } }
                let _ = child.kill();
                let start = Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => return Ok(status.success()),
                        Err(e) if e.raw_os_error() == Some(libc::ECHILD) => return Err(Failure::Reap),
                        Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                            Self::defer_reap(child);
                            return Err(Failure::Reap);
                        }
                        _ => {}
                    }
                    if start.elapsed() >= REAP_GRACE {
                        Self::defer_reap(child);
                        return Err(Failure::Reap);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        impl Drop for OwnedProcess {
            fn drop(&mut self) {
                if self.child.is_some() { let _ = self.retire(); }
            }
        }

        pub(super) fn run(cmd: &mut Command, timeout: Duration, limit: [usize; 2])
            -> Result<Vec<u8>, Failure> {
            let started = Instant::now();
            let mut process = OwnedProcess::spawn(cmd)?;
            collect(&mut process, limit, timeout, || started.elapsed(),
                || std::thread::sleep(Duration::from_millis(5)))
        }
    }

    pub(super) fn run(cmd: &mut Command, timeout: Duration, limit: [usize; 2]) -> Result<Vec<u8>, Failure> {
        #[cfg(target_os = "linux")]
        { linux::run(cmd, timeout, limit) }
        #[cfg(not(target_os = "linux"))]
        { let _ = (cmd, timeout, limit); Err(Failure::Unavailable) }
    }
}

use bounded_diag::Failure as DiagFailure;

fn checked_diagnostic_redaction(raw: &[u8]) -> Result<String, DiagFailure> {
    if raw.len() > DIAG_SECTION_LIMIT { return Err(DiagFailure::OutputLimit); }
    // Lossy conversion or binary/control characters can obscure a sensitive
    // token boundary. Never publish a partially decoded or truncated body.
    let text = std::str::from_utf8(raw).map_err(|_| DiagFailure::Redaction)?;
    if text.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
        return Err(DiagFailure::Redaction);
    }
    let clean = redact_diagnostic_text(text);
    if clean.len() > DIAG_SECTION_LIMIT { return Err(DiagFailure::OutputLimit); }
    Ok(clean)
}

fn diagnostic_text(result: Result<Vec<u8>, DiagFailure>) -> String {
    match result.and_then(|bytes| checked_diagnostic_redaction(&bytes)) {
        Ok(clean) => clean,
        Err(failure) => failure.safe_status().into(),
    }
}

fn run_readonly_cmd_capture(program: &str, args: &[&str]) -> Result<String, DiagFailure> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let result = bounded_diag::run(&mut cmd, DIAG_COLLECT_TIMEOUT, [DIAG_SECTION_LIMIT, DIAG_STDERR_LIMIT]);
    // If the process hasn't reaped, stop the transaction; do not start
    // additional collection/archiving while a helper may still own resources.
    if matches!(&result, Err(DiagFailure::Reap)) { return Err(DiagFailure::Reap); }
    Ok(diagnostic_text(result))
}

const DIAG_FILES: [&str; 5] = [
    "summary.json", "drm_outputs.txt", "decky_inventory.txt", "sway_outputs.txt", "journal_tail.txt",
];

fn write_diagnostic_sections<T>(
    sections: [String; 5],
    mut write: impl FnMut(&str, &[u8]) -> std::io::Result<()>,
    finish: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    // No archive/directory is returned until all five required files are
    // successfully written. A caller cannot accidentally ignore a leaf error.
    for (name, text) in DIAG_FILES.into_iter().zip(sections) {
        if text.len() > DIAG_SECTION_LIMIT { return Err(format!("diagnostic section {name} exceeded limit")); }
        write(name, text.as_bytes()).map_err(|e| format!("failed to write {name}: {e}"))?;
    }
    finish()
}

#[derive(Clone, Copy)]
enum DiagArchiver { Tar, Python }

enum DiagPackage {
    Archive(Vec<u8>),
    Directory,
}

fn choose_diagnostic_package(
    mut archive: impl FnMut(DiagArchiver) -> Result<Vec<u8>, DiagFailure>,
) -> Result<DiagPackage, String> {
    for tool in [DiagArchiver::Tar, DiagArchiver::Python] {
        match archive(tool) {
            // Exit success and complete bounded stdout are primary. The gzip
            // signature/minimum size also reject empty or non-archive stdout.
            Ok(bytes) if bytes.len() >= 18 && bytes.len() <= DIAG_ARCHIVE_LIMIT
                && bytes.starts_with(&[0x1f, 0x8b, 8]) =>
                return Ok(DiagPackage::Archive(bytes)),
            Err(DiagFailure::Reap) => return Err(DiagFailure::Reap.safe_status().trim().into()),
            _ => {}
        }
    }
    // Only a complete, already-redacted directory may be returned. Neither
    // compressor has ever received the final destination as a writable path.
    Ok(DiagPackage::Directory)
}

fn pack_diagnostic_directory(staging: &Path) -> Result<DiagPackage, String> {
    let parent = staging.parent().ok_or("invalid diagnostic staging parent")?;
    let name = staging.file_name().ok_or("invalid diagnostic staging name")?;
    choose_diagnostic_package(|tool| {
        let mut cmd;
        match tool {
            DiagArchiver::Tar => {
                cmd = Command::new("/usr/bin/tar");
                cmd.args(["-czf", "-", "--no-recursion", "-C"]).arg(parent).arg("--");
                for file in DIAG_FILES { cmd.arg(Path::new(name).join(file)); }
                // Do not accept inherited tar options that could redirect
                // archive output or traversal.
                cmd.env_remove("TAR_OPTIONS").env_remove("GZIP");
            }
            DiagArchiver::Python => {
                cmd = Command::new("python3");
                cmd.args(["-I", "-B", "-c",
                    "import os, sys, tarfile; t=tarfile.open(fileobj=sys.stdout.buffer, mode='w|gz'); [t.add(os.path.join(sys.argv[1], n), arcname=os.path.join(sys.argv[2], n), recursive=False) for n in sys.argv[3:]]; t.close()"])
                    .arg(staging).arg(name).args(DIAG_FILES);
            }
        }
        bounded_diag::run(&mut cmd, DIAG_ARCHIVE_TIMEOUT, [DIAG_ARCHIVE_LIMIT, DIAG_STDERR_LIMIT])
    })
}

fn publish_diagnostic_archive(dest: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| format!("failed to create destination directory: {e}"))?;
    // Same-directory staging, never opening the final name for writing.
    // No-clobber preserves any existing archive/configuration, and the
    // private temporary file is removed on write/sync/persist failure.
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("failed to stage diagnostic archive: {e}"))?;
    staged.write_all(bytes).and_then(|_| staged.as_file().sync_all())
        .map_err(|e| format!("failed to write diagnostic archive: {e}"))?;
    staged.persist_noclobber(dest).map_err(|e| format!("failed to publish diagnostic archive: {}", e.error))?;
    Ok(dest.to_path_buf())
}

/// Export a redacted diagnostic bundle (tar or Python, falling back only to
/// a complete redacted directory). Performs zero writes to system/Steam state.
pub fn export_diagnostic_bundle(output_path: Option<&Path>) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Unique private owner; never reuse a public predictable staging path
    // or remove another invocation's directory.
    let staging = tempfile::Builder::new().prefix(&format!("aurora-diag-{ts}-{pid}-"))
        .tempdir_in(std::env::temp_dir()).map_err(|e| format!("failed to create staging directory: {e}"))?;
    let staging_dir = staging.path();

    let rollback = std::env::current_exe()
        .map(|p| probe_rollback_readiness(&p))
        .unwrap_or(RollbackReadiness {
            available: false,
            prev_path: None,
            size_bytes: None,
        });

    let cached_manifest_path = client::store::config_dir().join("release_manifest.json");
    let manifest_status = read_small_diagnostic_text(&cached_manifest_path, DIAG_SECTION_LIMIT)
        .ok()
        .map(|raw| {
            match parse_and_compare_release_manifest(env!("CARGO_PKG_VERSION"),
                option_env!("GITHUB_SHA"), &raw) {
                UpdateCheckStatus::UpdateAvailable { latest_version, commit_short } => {
                    // The parsed version core is safe; arbitrary suffixes in
                    // cached input are not diagnostic status information.
                    let (major, minor, patch) = parse_semver_triple(&latest_version).unwrap_or_default();
                    format!("{:?}", UpdateCheckStatus::UpdateAvailable {
                        latest_version: format!("{major}.{minor}.{patch}"), commit_short })
                }
                other => format!("{other:?}"),
            }
        })
        .unwrap_or_else(|| "NotChecked".to_owned());

    let summary = serde_json::json!({
        "schema": 1,
        "timestamp_unix": ts,
        "arch": std::env::consts::ARCH,
        "os": std::env::consts::OS,
        "apply_pending_on_start": apply_pending_on_start(),
        "manifest_status": manifest_status,
        "rollback": rollback,
        "diagnostic_rows": diagnostic_rows(),
    });
    let summary_raw = serde_json::to_vec_pretty(&summary).map_err(|_| "failed to serialize diagnostic summary")?;
    let summary_text = checked_diagnostic_redaction(&summary_raw)
        .map_err(|e| e.safe_status().trim().to_owned())?;
    // Redaction must not turn the mandatory summary into malformed JSON.
    serde_json::from_str::<serde_json::Value>(&summary_text)
        .map_err(|_| "diagnostic summary redaction invalidated JSON")?;
    let sections = [
        summary_text,
        diagnostic_text(Ok(read_drm_outputs_readonly().into_bytes())),
        diagnostic_text(Ok(read_decky_inventory_readonly().into_bytes())),
        run_readonly_cmd_capture("swaymsg", &["-t", "get_outputs"]).map_err(|e| e.safe_status().trim().to_owned())?,
        run_readonly_cmd_capture("journalctl", &["--user", "-n", "200", "--no-pager"]).map_err(|e| e.safe_status().trim().to_owned())?,
    ];
    let package = write_diagnostic_sections(sections, |name, bytes| {
        use std::io::Write;
        // Even inside our private directory, never follow/overwrite a leaf
        // that already exists. A short write or sync failure vetoes packing.
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(staging_dir.join(name))?;
        file.write_all(bytes)?;
        file.sync_all()
    }, || pack_diagnostic_directory(staging_dir))?;
    match package {
        DiagPackage::Archive(bytes) => {
            let dest = output_path.map(Path::to_path_buf)
                .unwrap_or_else(|| staging_dir.with_extension("tar.gz"));
            publish_diagnostic_archive(&dest, &bytes)
        }
        DiagPackage::Directory => Ok(staging.keep()),
    }
}

fn read_small_diagnostic_text(path: &Path, limit: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(std::io::Error::other("invalid diagnostic input"));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit { return Err(std::io::Error::other("diagnostic input exceeded limit")); }
    String::from_utf8(bytes).map_err(|_| std::io::Error::other("invalid diagnostic input"))
}

#[cfg(test)]
mod diagnostic_bound_tests {
    use super::*;
    use bounded_diag::{Process, Stream};
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io;

    enum Step { Bytes(Vec<u8>), Eof, Block, Error }

    struct FakeProcess {
        out: VecDeque<Step>,
        err: VecDeque<Step>,
        reads: [usize; 2],
        exited: bool,
        success: bool,
        retire_fails: bool,
        retired: usize,
    }

    impl FakeProcess {
        fn new(out: Vec<Step>, err: Vec<Step>) -> Self {
            Self { out: out.into(), err: err.into(), reads: [0; 2], exited: true,
                success: true, retire_fails: false, retired: 0 }
        }
    }

    impl Process for FakeProcess {
        fn read(&mut self, stream: Stream, buf: &mut [u8]) -> io::Result<usize> {
            let (queue, index) = match stream {
                Stream::Out => (&mut self.out, 0),
                Stream::Err => (&mut self.err, 1),
            };
            self.reads[index] += 1;
            match queue.pop_front().unwrap_or(Step::Block) {
                Step::Bytes(bytes) => {
                    assert!(bytes.len() <= buf.len());
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                Step::Eof => Ok(0),
                Step::Block => Err(io::ErrorKind::WouldBlock.into()),
                Step::Error => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        fn exited(&mut self) -> io::Result<bool> { Ok(self.exited) }
        fn retire(&mut self) -> Result<bool, DiagFailure> {
            self.retired += 1;
            if self.retire_fails { Err(DiagFailure::Reap) } else { Ok(self.success) }
        }
    }

    fn run_fake(process: &mut FakeProcess, limit: [usize; 2]) -> Result<Vec<u8>, DiagFailure> {
        let tick = Cell::new(0u64);
        bounded_diag::collect(process, limit, std::time::Duration::from_millis(10),
            || { let at = tick.get(); tick.set(at + 1); std::time::Duration::from_millis(at) }, || {})
    }

    #[test]
    fn w52_diag_hung_or_inherited_pipe_times_out_and_retires_exactly_once() {
        let mut p = FakeProcess::new(vec![Step::Block], vec![Step::Block]);
        p.exited = false;
        assert_eq!(run_fake(&mut p, [8, 8]), Err(DiagFailure::Timeout));
        assert_eq!(p.retired, 1);
        assert!(p.reads[0] > 0 && p.reads[1] > 0);
        let mut inherited = FakeProcess::new(vec![Step::Eof], vec![Step::Block]);
        // Leader exited but a helper still owns stderr.
        assert_eq!(run_fake(&mut inherited, [8, 8]), Err(DiagFailure::Timeout));
        assert_eq!(inherited.retired, 1);
        inherited.retire_fails = true;
        assert_eq!(run_fake(&mut inherited, [8, 8]), Err(DiagFailure::Reap));
        assert_eq!(inherited.retired, 2);
    }

    #[test]
    fn w52_diag_dual_stream_caps_reap_and_discard_all_failed_output() {
        let mut p = FakeProcess::new(
            vec![Step::Bytes(b"ab".to_vec()), Step::Bytes(b"cd".to_vec()), Step::Eof],
            vec![Step::Bytes(b"xx".to_vec()), Step::Bytes(b"yy".to_vec()), Step::Eof]);
        assert_eq!(run_fake(&mut p, [4, 4]), Ok(b"abcd".to_vec()));
        assert_eq!(p.reads, [3, 3]);
        assert_eq!(p.retired, 1);
        for limits in [[3, 8], [8, 3]] {
            let mut p = FakeProcess::new(
                vec![Step::Bytes(b"ab".to_vec()), Step::Bytes(b"cd".to_vec()), Step::Eof],
                vec![Step::Bytes(b"xy".to_vec()), Step::Bytes(b"z!".to_vec()), Step::Eof]);
            assert_eq!(run_fake(&mut p, limits), Err(DiagFailure::OutputLimit));
            assert_eq!(p.retired, 1);
        }
        let mut nonzero = FakeProcess::new(vec![Step::Bytes(b"token=RAW".to_vec()), Step::Eof],
            vec![Step::Bytes(b"secret=RAW".to_vec()), Step::Eof]);
        nonzero.success = false;
        let safe = diagnostic_text(run_fake(&mut nonzero, [32, 32]));
        assert_eq!(safe, DiagFailure::Exit.safe_status());
        assert!(!safe.contains("RAW"));
        let mut broken = FakeProcess::new(vec![Step::Error], vec![]);
        assert_eq!(run_fake(&mut broken, [8, 8]), Err(DiagFailure::Io));
        assert_eq!(broken.retired, 1);
    }

    #[test]
    fn w52_diag_redaction_is_whole_body_or_safe_status_never_partial() {
        let clean = diagnostic_text(Ok(b"cookie=EARLY password=LATE\nnormal\n".to_vec()));
        assert!(!clean.contains("EARLY") && !clean.contains("LATE"));
        assert!(clean.contains("<REDACTED>") && clean.contains("normal"));
        let embedded = diagnostic_text(Ok(b"credential=Bearer RAW_AUTH\njwt=eyJRAW.one.two\n".to_vec()));
        assert!(!embedded.contains("RAW_AUTH") && !embedded.contains("eyJRAW"));
        assert!(embedded.contains("<REDACTED_TOKEN>"));
        assert_eq!(diagnostic_text(Ok(vec![b'a', 0xff, b'b'])), DiagFailure::Redaction.safe_status());
        assert_eq!(diagnostic_text(Ok(b"secret\0RAW".to_vec())), DiagFailure::Redaction.safe_status());
        assert_eq!(diagnostic_text(Ok(vec![b'x'; DIAG_SECTION_LIMIT + 1])), DiagFailure::OutputLimit.safe_status());
    }

    #[test]
    fn w52_diag_each_required_write_failure_prevents_any_archive_publication() {
        for bad in DIAG_FILES {
            let finished = Cell::new(false);
            let mut names = Vec::new();
            let result = write_diagnostic_sections(std::array::from_fn(|_| "redacted mock".into()), |name, _| {
                names.push(name.to_owned());
                if name == bad { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(()) }
            }, || { finished.set(true); Ok(()) });
            assert!(result.unwrap_err().contains(bad));
            assert!(!finished.get());
            assert_eq!(names.last().map(String::as_str), Some(bad));
        }
        let mut names = Vec::new();
        assert_eq!(write_diagnostic_sections(std::array::from_fn(|_| "redacted mock".into()), |name, _| {
            names.push(name.to_owned()); Ok(())
        }, || Ok("finished")), Ok("finished"));
        assert_eq!(names.iter().map(String::as_str).collect::<Vec<_>>(), DIAG_FILES);
    }

    #[test]
    fn w52_diag_archive_selection_success_fallback_and_reap_failure_are_distinct() {
        // This is a mock compressor receipt, not a real generated archive.
        let mock = || { let mut v = vec![0u8; 18]; v[..3].copy_from_slice(&[0x1f, 0x8b, 8]); v };
        let mut calls = 0;
        let package = choose_diagnostic_package(|tool| {
            calls += 1;
            assert!(matches!(tool, DiagArchiver::Tar));
            Ok(mock())
        }).unwrap();
        assert!(matches!(package, DiagPackage::Archive(bytes) if bytes == mock()));
        assert_eq!(calls, 1);
        let mut calls = 0;
        let package = choose_diagnostic_package(|tool| {
            calls += 1;
            match tool { DiagArchiver::Tar => Err(DiagFailure::Timeout), DiagArchiver::Python => Ok(mock()) }
        }).unwrap();
        assert!(matches!(package, DiagPackage::Archive(bytes) if bytes == mock()));
        assert_eq!(calls, 2);
        assert!(matches!(choose_diagnostic_package(|_| Ok(vec![0, 1])).unwrap(), DiagPackage::Directory));
        let mut calls = 0;
        assert!(choose_diagnostic_package(|_| { calls += 1; Err(DiagFailure::Reap) }).is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn w52_diag_publish_staged_bytes_never_overwrite_existing_fixture() {
        // Isolated synthetic paths only; no archive tool or actual logs.
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("fixture.tar.gz");
        std::fs::write(&destination, b"existing fixture").unwrap();
        assert!(publish_diagnostic_archive(&destination, b"new synthetic bytes").is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing fixture");
        let fresh = dir.path().join("fresh.tar.gz");
        assert_eq!(publish_diagnostic_archive(&fresh, b"complete synthetic bytes").unwrap(), fresh);
        assert_eq!(std::fs::read(&fresh).unwrap(), b"complete synthetic bytes");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "only final fixture names remain");
    }
}

pub(crate) fn update_rehearsal_enabled() -> bool {
    std::env::var_os("AURORA_QA_UPDATE_REHEARSAL").as_deref() == Some(std::ffi::OsStr::new("1"))
}

pub(crate) fn run_isolated_update_recovery_rehearsal() -> std::io::Result<()> {
    recovery_rehearsal::run()
}

// Explicit QA only: no external directory argument, executable lookup or installer path.
// The caller owns this fresh TempDir; published entries are non-executable fixture bytes.
mod recovery_rehearsal {
    use std::{fs, io::{self, Read, Write}};
    use tempfile::{NamedTempFile, TempDir};
    use sha2::{Digest, Sha256};

    const CURRENT: &str = "current.fixture";
    const PREVIOUS: &str = "previous.fixture";
    const PART: &str = "incoming.part";
    const GOOD: &[u8] = b"aurora-qa: complete baseline\n";
    const TORN: &[u8] = b"aurora-qa: incom";
    const CANDIDATE: &[u8] = b"aurora-qa: next image\n";
    const CORRUPT: &[u8] = b"aurora-qa: next imagf\n";
    const GOOD_DIGEST: &str = "ff3be49fd593d45933cd7176bcb794a56a5aae31d542e47d8096b7ae4f2b02e8";
    const CANDIDATE_DIGEST: &str = "c53e191485ceddcc5bf34806b3a26b5ecfba7428610d560cb206e9c69e553b5c";

    fn matches_digest(data: &[u8], expected: &str) -> bool {
        format!("{:x}", Sha256::digest(data)) == expected
    }

    fn rejected_candidate(data: &[u8]) -> bool {
        data == TORN || (data.len() == CANDIDATE.len() && data.starts_with(b"aurora-qa: next ")
            && !matches_digest(data, CANDIDATE_DIGEST))
    }
    const LIMIT: u64 = 128;

    fn invalid() -> io::Error { io::Error::new(io::ErrorKind::InvalidData, "unexpected QA fixture") }

    fn read(dir: &TempDir, name: &str) -> io::Result<Option<Vec<u8>>> {
        let path = dir.path().join(name);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        if !meta.is_file() || meta.len() > LIMIT { return Err(invalid()); }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 { return Err(invalid()); }
        }
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > LIMIT { return Err(invalid()); }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT { return Err(invalid()); }
        Ok(Some(bytes))
    }

    fn sync_directory(dir: &TempDir) -> io::Result<()> {
        #[cfg(unix)]
        { fs::File::open(dir.path())?.sync_all()?; }
        let _ = dir;
        Ok(())
    }

    // The only mutating helper has no externally supplied path or payload.
    // Even inside the fixture, refuse unknown bytes rather than guessing what to replace.
    fn recover(dir: &TempDir) -> io::Result<bool> {
        let previous = read(dir, PREVIOUS)?.ok_or_else(invalid)?;
        let current = read(dir, CURRENT)?;
        let part = read(dir, PART)?;
        if !matches_digest(&previous, GOOD_DIGEST) { return Err(invalid()); }
        let already_good = current.as_deref().is_some_and(|v| matches_digest(v, GOOD_DIGEST));
        match part.as_deref() {
            None if already_good => return Ok(false),
            None => {} // Interrupted after staging was removed but before publication.
            Some(bytes) if rejected_candidate(bytes) => {}
            _ => return Err(invalid()),
        }
        match current.as_deref() {
            Some(_) if already_good => {}
            Some(bytes) if !rejected_candidate(bytes) => return Err(invalid()),
            _ => {
                let mut temp = NamedTempFile::new_in(dir.path())?;
                temp.write_all(&previous)?;
                temp.as_file().sync_all()?;
                temp.persist(dir.path().join(CURRENT)).map_err(|e| e.error)?;
                sync_directory(dir)?;
            }
        }
        if !read(dir, CURRENT)?.as_deref().is_some_and(|v| matches_digest(v, GOOD_DIGEST)) {
            return Err(invalid());
        }
        // Only discard a recognized, rejected staging file after a verified reread.
        if part.is_some() { fs::remove_file(dir.path().join(PART))?; }
        sync_directory(dir)?;
        Ok(true)
    }

    pub(super) fn run() -> io::Result<()> {
        let dir = tempfile::Builder::new().prefix("aurora-qa-recovery-").tempdir()?;
        rehearse_in(dir)
    }

    fn rehearse_in(dir: TempDir) -> io::Result<()> {
        fs::write(dir.path().join(PREVIOUS), GOOD)?;
        for rejected in [TORN, CORRUPT] {
            fs::write(dir.path().join(CURRENT), rejected)?;
            fs::write(dir.path().join(PART), rejected)?;
            if !recover(&dir)? || recover(&dir)? || read(&dir, CURRENT)?.as_deref() != Some(GOOD) {
                return Err(invalid());
            }
        }
        dir.close()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn interrupted_stages_restore_verified_bytes_and_replay_cleanly() {
            for value in [None, Some(TORN), Some(GOOD)] {
                let dir = tempfile::tempdir().unwrap();
                if let Some(bytes) = value { fs::write(dir.path().join(CURRENT), bytes).unwrap(); }
                fs::write(dir.path().join(PREVIOUS), GOOD).unwrap();
                fs::write(dir.path().join(PART), TORN).unwrap();
                assert!(recover(&dir).unwrap());
                assert_eq!(read(&dir, CURRENT).unwrap().as_deref(), Some(GOOD));
                assert_eq!(read(&dir, PREVIOUS).unwrap().as_deref(), Some(GOOD));
                assert!(!recover(&dir).unwrap());
            }
            run().unwrap();
        }

        #[test]
        fn successful_rehearsal_removes_the_owned_directory_and_leaves_its_parent_untouched() {
            let parent = tempfile::tempdir().unwrap();
            let dir = tempfile::Builder::new().prefix("aurora-qa-recovery-").tempdir_in(parent.path()).unwrap();
            let path = dir.path().to_owned();
            let sentinel = parent.path().join("do-not-touch");
            fs::write(&sentinel, b"unchanged").unwrap();
            rehearse_in(dir).unwrap();
            assert!(!path.exists());
            assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
            assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
        }

        #[test]
        fn digest_failure_with_or_without_staging_restores_only_the_verified_baseline() {
            assert_eq!(CANDIDATE.len(), CORRUPT.len());
            assert!(matches_digest(CANDIDATE, CANDIDATE_DIGEST));
            assert!(!matches_digest(CORRUPT, CANDIDATE_DIGEST));
            for part in [None, Some(CORRUPT)] {
                let dir = tempfile::tempdir().unwrap();
                fs::write(dir.path().join(PREVIOUS), GOOD).unwrap();
                fs::write(dir.path().join(CURRENT), CORRUPT).unwrap();
                if let Some(bytes) = part { fs::write(dir.path().join(PART), bytes).unwrap(); }
                assert!(recover(&dir).unwrap());
                assert_eq!(read(&dir, CURRENT).unwrap().as_deref(), Some(GOOD));
                assert!(read(&dir, PART).unwrap().is_none());
                assert!(!recover(&dir).unwrap());
            }
        }

        #[test]
        fn absent_verified_previous_never_publishes_or_consumes_staging() {
            for current in [None, Some(TORN), Some(GOOD)] {
                let dir = tempfile::tempdir().unwrap();
                if let Some(bytes) = current {
                    fs::write(dir.path().join(CURRENT), bytes).unwrap();
                }
                fs::write(dir.path().join(PART), CORRUPT).unwrap();
                assert_eq!(recover(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
                assert_eq!(read(&dir, CURRENT).unwrap().as_deref(), current);
                assert_eq!(read(&dir, PART).unwrap().as_deref(), Some(CORRUPT));
                assert!(read(&dir, PREVIOUS).unwrap().is_none());
            }
        }

        #[test]
        fn non_regular_staging_preserves_current_and_verified_previous() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(CURRENT), TORN).unwrap();
            fs::write(dir.path().join(PREVIOUS), GOOD).unwrap();
            fs::create_dir(dir.path().join(PART)).unwrap();
            assert_eq!(recover(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(dir.path().join(PART).is_dir());
            assert_eq!(read(&dir, CURRENT).unwrap().as_deref(), Some(TORN));
            assert_eq!(read(&dir, PREVIOUS).unwrap().as_deref(), Some(GOOD));
        }

        #[test]
        fn refuse_unrecognized_or_oversized_evidence_without_mutation() {
            for (slot, bad) in [(CURRENT, b"unrelated".as_slice()), (PREVIOUS, TORN),
                                (PREVIOUS, CORRUPT), (PART, GOOD), (PART, CANDIDATE), (PART, &[b'q'; 129][..])] {
                let dir = tempfile::tempdir().unwrap();
                fs::write(dir.path().join(PREVIOUS), GOOD).unwrap();
                fs::write(dir.path().join(CURRENT), TORN).unwrap();
                fs::write(dir.path().join(PART), TORN).unwrap();
                fs::write(dir.path().join(slot), bad).unwrap();
                let names = [PREVIOUS, CURRENT, PART];
                let before = names.map(|p| fs::read(dir.path().join(p)).unwrap());
                assert!(recover(&dir).is_err());
                assert_eq!(before, names.map(|p| fs::read(dir.path().join(p)).unwrap()));
            }
        }

        #[cfg(unix)]
        #[test]
        fn linked_current_is_never_followed_or_replaced() {
            let dir = tempfile::tempdir().unwrap();
            let sentinel = tempfile::NamedTempFile::new().unwrap();
            fs::write(sentinel.path(), b"untouched").unwrap();
            std::os::unix::fs::symlink(sentinel.path(), dir.path().join(CURRENT)).unwrap();
            fs::write(dir.path().join(PREVIOUS), GOOD).unwrap();
            fs::write(dir.path().join(PART), TORN).unwrap();
            assert!(recover(&dir).is_err());
            assert_eq!(fs::read(sentinel.path()).unwrap(), b"untouched");
            assert!(fs::symlink_metadata(dir.path().join(CURRENT)).unwrap().is_symlink());
        }
    }
}

pub fn settings_ui(ui: &mut Ui, t: &Theme) {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(w::text_semibold(t!("Aurora client"), 14.0, t.text));
        ui.add_space(4.0);
        for (label, value) in details() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add_space(6.0);
        for (label, value) in client_manual_rows() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add(egui::Label::new(WORKFLOW_URL).wrap().selectable(true));
        ui.label(w::text(
            t!("Check successful runs manually. Compare the commit and confirm the archive is still available. Aurora does not check online or install updates."),
            12.5,
            t.text_dim,
        ));
        ui.label(w::text(
            t!("The Linux ARM64 workflow in 54pkp/Aurora-ARM64 publishes the base client. Verify the build and SHA-256. Keep your current bundle for rollback."),
            12.5,
            t.text_dim,
        ));
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        // Opt-in AND an explicit click, never part of startup or the normal update check.
        if update_rehearsal_enabled() {
            let id = ui.make_persistent_id("isolated-update-rehearsal-result");
            if ui.button(t!("Test interrupted update recovery in a temporary folder")).clicked() {
                let ok = run_isolated_update_recovery_rehearsal().is_ok();
                ui.ctx().data_mut(|d| d.insert_temp(id, ok));
            }
            if let Some(ok) = ui.ctx().data(|d| d.get_temp::<bool>(id)) {
                ui.label(if ok { t!("Temporary rollback verified") } else { t!("Temporary rollback not verified") });
            }
        }
        let (sys_label, sys_value) = system_driver_row();
        ui.label(w::text_semibold(sys_label, 14.0, t.text));
        ui.add_space(4.0);
        ui.label(w::text(sys_value, 13.0, t.text));
        ui.label(w::text(
            t!("OS, kernel, and graphics driver updates are managed separately by the system. Leaving or cancelling never downloads, replaces files, reboots, or switches sessions."),
            12.5,
            t.text_dim,
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    const ZERO_REV: &str = "0000000000000000000000000000000000000000";

    const CANDIDATE: &str =
        "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-m18g-w52-01234567";

    #[test]
    fn shows_only_matching_workflow_and_full_revision() {
        // Exercise compile-time evaluation itself, not a second runtime
        // approximation of the value retained in the executable.
        const MAIN: BuildOrigin = build_origin(Some(REPOSITORY), Some(WORKFLOW), Some(REV));
        const INTEGRATION: BuildOrigin = build_origin(Some(REPOSITORY), Some(CANDIDATE), Some(REV));
        assert_eq!(MAIN, BuildOrigin::Repository(*b"0123456789ab"));
        assert_eq!(MAIN, INTEGRATION);
        for workflow in [WORKFLOW, CANDIDATE] {
            for invalid in [
                "950ada7",
                "0123456789abcdef0123456789abcdef0123456g",
                "0123456789ABCDEF0123456789ABCDEF01234567",
                ZERO_REV,
                "0123456789abcdef0123456789abcdef0123456\n",
                "",
                "0123456789abcdef0123456789abcdef012345678",
            ] {
                assert_eq!(build_origin(Some(REPOSITORY), Some(workflow), Some(invalid)), BuildOrigin::Unknown);
            }
            assert_eq!(build_origin(Some(REPOSITORY), Some(workflow), None), BuildOrigin::Unknown);
        }
        for (repo, workflow, sha) in [
            (Some(REPOSITORY), None, Some(REV)),
            (None, Some(WORKFLOW), Some(REV)),
            (Some("other/repo"), Some(WORKFLOW), Some(REV)),
            (Some("54pkp/aurora-arm64"), Some(CANDIDATE), Some(REV)),
            (Some(REPOSITORY), Some("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/main"), Some(REV)),
            (Some(REPOSITORY), Some("other/repo/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64"), Some(REV)),
            (None, None, Some(REV)),
            (None, Some(CANDIDATE), None),
            (Some(REPOSITORY), None, None),
            (Some(""), Some(CANDIDATE), Some(REV)),
        ] {
            assert_eq!(build_origin(repo, workflow, sha), BuildOrigin::Unknown);
        }
        assert_eq!(build_origin(None, None, None), BuildOrigin::Local);
    }

    #[test]
    fn candidate_build_origin_rejects_spoofed_names_refs_and_sha_binding() {
        for branch in [
            "m1-w52-01234567",
            "m18g-w52-01234567",
            "m4r-w53-01234567",
            "m19aa-w102-01234567",
        ] {
            let reference = format!("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-{branch}");
            assert_eq!(build_origin(Some(REPOSITORY), Some(&reference), Some(REV)),
                BuildOrigin::Repository(*b"0123456789ab"), "{branch}");
        }
        const ACTUAL: BuildOrigin = build_origin(
            Some(REPOSITORY),
            Some("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-m18g-w52-5c05177d"),
            Some("5c05177d96d548ac79b87e259a7dd88e38d18b1d"),
        );
        assert_eq!(ACTUAL, BuildOrigin::Repository(*b"5c05177d96d5"));
        for branch in [
            "m-w52-01234567", "m0-w52-01234567", "m018g-w52-01234567",
            "m18G-w52-01234567", "m18g1-w52-01234567", "m18-g-w52-01234567",
            "m18g-sway-w52-01234567", "m18446744073709551616-w52-01234567",
            "m18g-w51-01234567", "m18g-w0-01234567", "m18g-w052-01234567",
            "m18g-w+52-01234567", "m18g-w52a-01234567", "m18g-w18446744073709551616-01234567",
            "m18g-w52-0123456", "m18g-w52-012345678", "m18g-w52-11234567",
            "m18g-w52-0123456G", "m18g-w52-01234567-extra", "m18g-w52-01234567/extra",
            "m18g-w52-01234567 ", "m18g-w52-01234567\n", "/m18g-w52-01234567",
            "m１８g-w52-01234567", "m18g-w５２-01234567",
        ] {
            let reference = format!("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-{branch}");
            assert_eq!(build_origin(Some(REPOSITORY), Some(&reference), Some(REV)),
                BuildOrigin::Unknown, "{branch:?}");
        }
        for reference in [
            "other/repo/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64evil/.github/workflows/linux-arm64.yml@refs/heads/int/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yaml@refs/heads/int/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/../workflows/linux-arm64.yml@refs/heads/int/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/tags/int/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/qa/aurora-arm-tests-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/int/other/aurora-m18g-w52-01234567",
            "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64-spoof",
        ] {
            assert_eq!(build_origin(Some(REPOSITORY), Some(reference), Some(REV)),
                BuildOrigin::Unknown, "{reference:?}");
        }
        let same_prefix_other_sha = "01234567aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(build_origin(Some(REPOSITORY), Some(CANDIDATE), Some(same_prefix_other_sha)),
            BuildOrigin::Repository(*b"01234567aaaa"));
        assert_eq!(build_origin(Some(REPOSITORY), Some(CANDIDATE), Some("1123456789abcdef0123456789abcdef01234567")),
            BuildOrigin::Unknown);
    }

    #[test]
    fn same_source_main_or_candidate_details_ignore_run_and_attempt() {
        assert_eq!(details(), details_for(env!("CARGO_PKG_VERSION"), COMPILED_ORIGIN));
        let main = details_for("0.9.1", build_origin(Some(REPOSITORY), Some(WORKFLOW), Some(REV)));
        let candidate = details_for("0.9.1", build_origin(Some(REPOSITORY), Some(CANDIDATE), Some(REV)));
        assert_eq!(main, candidate);
        assert_eq!(main[0].1, "0.9.1 · 0123456789ab");
        assert_eq!(main[1].1, REPOSITORY);

        // Run number and attempt remain independent CI evidence. Neither
        // valid nor malformed legacy counter values can participate in the
        // product identity: its actual API only accepts normalized origin.
        for run in [None, Some("42"), Some(""), Some("0"), Some("-1"), Some("+4"),
            Some("04"), Some("1 "), Some("1\n"), Some("18446744073709551616")] {
            for attempt in [None, Some("1"), Some("2"), Some(""), Some("0"), Some("-1"),
                Some("+4"), Some("04"), Some("1 "), Some("1\n"), Some("18446744073709551616")] {
                let independent_ci_evidence = (Some(REPOSITORY), Some(CANDIDATE), Some(REV), run, attempt);
                let origin = build_origin(independent_ci_evidence.0, independent_ci_evidence.1, independent_ci_evidence.2);
                assert_eq!(details_for("0.9.1", origin), main);
            }
        }
        assert_eq!(manual_check()[2].1, ARCHIVE);
    }

    #[test]
    fn details_separate_verified_ci_build_from_local_and_untrusted_builds() {
        let ci = details_for("0.9.1", build_origin(Some(REPOSITORY), Some(WORKFLOW), Some(REV)));
        assert_eq!(ci[0].1, "0.9.1 · 0123456789ab");
        assert_eq!(ci[1].1, REPOSITORY);

        let local = details_for("0.9.1", build_origin(None, None, None));
        assert_eq!(local[0].1, "0.9.1");
        assert_eq!(local[1].1, t!("Local build"));
        assert!(!local[1].1.contains(REPOSITORY));
        assert!(!local[1].1.contains("42"));

        // Same repository string cannot be used to endorse a malformed
        // source reference or SHA; neither attaches unverified counters.
        for origin in [
            build_origin(Some(REPOSITORY), Some(WORKFLOW), Some(ZERO_REV)),
            build_origin(Some(REPOSITORY), Some(CANDIDATE), Some(ZERO_REV)),
            build_origin(Some("other/repo"), Some(WORKFLOW), Some(REV)),
            build_origin(Some(REPOSITORY), Some("refs/heads/main"), Some(REV)),
        ] {
            let untrusted = details_for("0.9.1", origin);
            assert_eq!(untrusted[0].1, "0.9.1");
            assert_eq!(untrusted[1].1, t!("Unknown"));
            assert!(!untrusted[1].1.contains(REPOSITORY));
            assert!(!untrusted[1].1.contains("42"));
            assert_ne!(local[1].1, untrusted[1].1);
        }
    }

    #[test]
    fn manual_check_separates_client_source_pending_state_and_system_drivers() {
        let rows = manual_check();
        let labels: HashSet<&str> = rows.iter().map(|(label, _)| *label).collect();
        assert_eq!(labels.len(), rows.len());
        assert!(rows.iter().all(|(label, value)| !label.is_empty() && !value.is_empty()));
        assert_eq!(rows[0].1, REPOSITORY);
        assert_eq!(rows[1].1, BRANCH);
        assert_eq!(rows[2].1, ARCHIVE);
        assert_ne!(rows[3].0, rows[4].0);
        assert_ne!(rows[3].1, rows[4].1);
        assert!(rows.iter().all(|(_, value)| !value.contains("mollie2999/Aurora")));
    }

    #[test]
    fn client_update_action_is_local_and_never_applies_pending() {
        assert!(!apply_pending_on_start());
        assert!(is_read_only_manual_updater());
        assert!(matches!(about(), extensions::Action::Navigate { page, arg }
            if page == "settings" && arg.as_deref() == Some("about")));
        assert!(details()[0].0.ends_with("Linux ARM64"));
    }

    #[test]
    fn diagnostic_rows_preserve_read_only_manual_check_invariants() {
        assert!(!apply_pending_on_start());
        let rows = diagnostic_rows();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty()));
        assert!(rows.iter().any(|(_, v)| v == REPOSITORY));
        assert!(rows.iter().any(|(_, v)| v == BRANCH));
        assert!(rows.iter().any(|(_, v)| v == ARCHIVE));
        assert!(rows.iter().all(|(_, v)| !v.contains("mollie2999/Aurora")));
    }

    #[test]
    fn diagnostic_redaction_strips_steamids_tokens_psks_and_home_paths() {
        let raw = "\
user=76561198012345678 path=/home/odinuser/.config/aurora/prefs.json
Authorization: Bearer secret-oauth-token-12345
jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.signature123
802-11-wireless-security.psk:MySuperSecretWifiPass
refresh_token=abc123def456
normal line without secrets 12345
";
        let clean = redact_diagnostic_text(raw);
        assert!(!clean.contains("76561198012345678"));
        assert!(!clean.contains("odinuser"));
        assert!(!clean.contains("secret-oauth-token-12345"));
        assert!(!clean.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!clean.contains("MySuperSecretWifiPass"));
        assert!(!clean.contains("abc123def456"));
        assert!(clean.contains("<REDACTED_STEAMID>"));
        assert!(clean.contains("<REDACTED_USER>"));
        assert!(clean.contains("<REDACTED>"));
        assert!(clean.contains("normal line without secrets 12345"));
    }

    #[test]
    fn release_manifest_comparison_and_rollback_probe_are_read_only() {
        let newer = r#"{"version":"0.9.2","commit_sha":"0123456789abcdef0123456789abcdef01234567","archive_name":"Aurora-Linux-aarch64.tar.gz"}"#;
        assert_eq!(
            parse_and_compare_release_manifest("0.9.1", Some(REV), newer),
            UpdateCheckStatus::UpdateAvailable {
                latest_version: "0.9.2".into(),
                commit_short: Some("0123456789ab".into()),
            }
        );
        assert_eq!(
            parse_and_compare_release_manifest("0.9.2", Some(REV), newer),
            UpdateCheckStatus::UpToDate
        );
        let invalid_digest = newer.replace("\"archive_name\":", "\"sha256\":\"f00\",\"archive_name\":");
        assert_eq!(parse_and_compare_release_manifest("0.9.1", None, &invalid_digest), UpdateCheckStatus::InvalidManifest);
        let wrong_archive = r#"{"version":"0.9.9","archive_name":"Aurora-Windows.exe"}"#;
        assert_eq!(
            parse_and_compare_release_manifest("0.9.1", Some(REV), wrong_archive),
            UpdateCheckStatus::InvalidManifest
        );

        let fixture = tempfile::tempdir().unwrap();
        let tmp = fixture.path();
        let exe = tmp.join("aurora");
        std::fs::write(&exe, b"bin").unwrap();
        assert!(!probe_rollback_readiness(&exe).available);
        std::fs::write(tmp.join("aurora.prev"), b"prev-bin").unwrap();
        let ready = probe_rollback_readiness(&exe);
        assert!(ready.available);
        assert_eq!(ready.size_bytes, Some(8));
        fixture.close().unwrap();
    }
}
