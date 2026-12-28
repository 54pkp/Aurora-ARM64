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

// Build labels only. They do not authenticate an archive or authorize an update.
// Never display an unchecked environment string or invent a local revision.
fn identity(workflow: Option<&str>, sha: Option<&'static str>) -> (&'static str, Option<&'static str>) {
    match (workflow, sha) {
        (Some(WORKFLOW), Some(s))
            if s.len() == 40
                && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && s.bytes().any(|b| b != b'0') =>
        {
            (REPOSITORY, Some(&s[..12]))
        }
        (None, None) => (t!("Local build"), None),
        _ => (t!("Unknown"), None),
    }
}

// Workflow counters distinguish builds that share the same package version.
// They are labels, never a version ordering or proof of an available update.
fn run_label(number: Option<&str>, attempt: Option<&str>) -> Option<String> {
    fn counter(value: &str) -> Option<u64> {
        let n = value.parse::<u64>().ok()?;
        (n > 0 && value == n.to_string()).then_some(n)
    }
    let run = counter(number?)?;
    let attempt = counter(attempt?)?;
    Some(t!("Run #{run} (attempt {attempt})", run = run, attempt = attempt))
}

fn details_for(
    version: &str,
    workflow: Option<&str>,
    sha: Option<&'static str>,
    run_number: Option<&str>,
    run_attempt: Option<&str>,
) -> [(String, String); 3] {
    let (source, revision) = identity(workflow, sha);
    let source = match revision.and_then(|_| run_label(run_number, run_attempt)) {
        Some(label) => format!("{source} · {label}"),
        None => source.to_owned(),
    };
    let build = match revision {
        Some(short) => format!("{version} · {short}"),
        None => version.to_owned(),
    };
    [
        (format!("{} · Linux ARM64", t!("Aurora version")), build),
        (t!("Build source").into(), source),
        (t!("Updates").into(), t!("Manual updates only").into()),
    ]
}

/// The actual Odin updater boundary, shared by diagnostic labels and the
/// native System settings reader. This is an access description, NOT proof
/// that the external OS has no updater. No source is authenticated here:
/// OS policy is owned externally and Aurora distributes manual archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedChannelOwner { Os, Aurora }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedReadAccess {
    ExternalOsNoAdapter,
    ManualArchiveNoVerifier,
}

impl ManagedReadAccess {
    fn manual_label(self) -> &'static str {
        match self {
            Self::ExternalOsNoAdapter => t!("Managed separately by the OS; Aurora never installs or reboots"),
            Self::ManualArchiveNoVerifier => t!("None (manual replacement only)"),
        }
    }
}

/// Typed inspection of the existing updater implementation. Read-only,
/// no execution, no cache, no service activation and no network. Build
/// identities and hashes validated by the local comparison are not a
/// publisher verifier; never promote a cache to this channel read port.
pub(crate) const fn managed_channel_read_access(owner: ManagedChannelOwner) -> ManagedReadAccess {
    match owner {
        ManagedChannelOwner::Os => ManagedReadAccess::ExternalOsNoAdapter,
        ManagedChannelOwner::Aurora => ManagedReadAccess::ManualArchiveNoVerifier,
    }
}
fn client_manual_rows() -> [(&'static str, &'static str); 4] {
    [
        ("GitHub Actions", REPOSITORY),
        ("Linux ARM64", BRANCH),
        (t!("Base client archive"), ARCHIVE),
        (t!("Pending client update"), managed_channel_read_access(ManagedChannelOwner::Aurora).manual_label()),
    ]
}

fn system_driver_row() -> (&'static str, &'static str) {
    (
        t!("System and driver updates"),
        managed_channel_read_access(ManagedChannelOwner::Os).manual_label(),
    )
}

pub fn manual_check() -> [(&'static str, &'static str); 5] {
    let [repo, branch, archive, pending] = client_manual_rows();
    [repo, branch, archive, pending, system_driver_row()]
}

pub fn details() -> [(String, String); 3] {
    details_for(
        env!("CARGO_PKG_VERSION"),
        option_env!("GITHUB_WORKFLOW_REF"),
        option_env!("GITHUB_SHA"),
        option_env!("GITHUB_RUN_NUMBER"),
        option_env!("GITHUB_RUN_ATTEMPT"),
    )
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
        let mut tokens: Vec<String> = Vec::new();
        let mut redact_next = false;
        for part in line.split_whitespace() {
            if redact_next {
                tokens.push("<REDACTED_TOKEN>".to_owned());
                redact_next = false;
            } else if part.eq_ignore_ascii_case("bearer") {
                tokens.push(part.to_owned());
                redact_next = true;
            } else if part.starts_with("eyJ") && part.matches('.').count() >= 2 {
                tokens.push("<REDACTED_TOKEN>".to_owned());
            } else {
                tokens.push(part.to_owned());
            }
        }
        let rebuilt = tokens.join(" ");
        return redact_sensitive_kv(&rebuilt, SENSITIVE_KEYS);
    }
    redact_sensitive_kv(line, SENSITIVE_KEYS)
}

fn redact_sensitive_kv(line: &str, keys: &[&str]) -> String {
    let lower = line.to_ascii_lowercase();
    for key in keys {
        if let Some(pos) = lower.find(key) {
            let after_key = &line[pos + key.len()..];
            if let Some(sep_idx) = after_key.find(['=', ':']) {
                let prefix_end = pos + key.len() + sep_idx + 1;
                return format!("{} <REDACTED>", line[..prefix_end].trim_end());
            }
        }
    }
    line.to_owned()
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
        let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        names.sort();
        for path in names {
            let status_path = path.join("status");
            if let Ok(status) = std::fs::read_to_string(&status_path) {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");
                let enabled = std::fs::read_to_string(path.join("enabled"))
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
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    if names.is_empty() {
        "no Decky plugins installed\n".to_owned()
    } else {
        format!("{}\n", names.join("\n"))
    }
}

fn run_readonly_cmd_capture(program: &str, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(out) if out.status.success() => {
            redact_diagnostic_text(&String::from_utf8_lossy(&out.stdout))
        }
        Ok(out) => redact_diagnostic_text(&format!(
            "command `{program}` exited with {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )),
        Err(err) => format!("command `{program}` unavailable: {err}\n"),
    }
}

/// Export a strictly redacted diagnostic bundle (`.tar.gz` via `/usr/bin/tar` or
/// `python3 -I -B` stdlib `tarfile`, falling back to a redacted directory) for
/// `--odin-diag-bundle`. Performs zero writes to `/run/vela-npu/power/` or Steam VDFs.
pub fn export_diagnostic_bundle(output_path: Option<&Path>) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let staging_name = format!("aurora-diag-{ts}-{pid}");
    let staging_parent = std::env::temp_dir();
    let staging_dir = staging_parent.join(&staging_name);
    std::fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("failed to create staging directory: {e}"))?;

    let rollback = std::env::current_exe()
        .map(|p| probe_rollback_readiness(&p))
        .unwrap_or(RollbackReadiness {
            available: false,
            prev_path: None,
            size_bytes: None,
        });

    let cached_manifest_path = client::store::config_dir().join("release_manifest.json");
    let manifest_status = std::fs::read_to_string(&cached_manifest_path)
        .ok()
        .map(|raw| {
            format!(
                "{:?}",
                parse_and_compare_release_manifest(
                    env!("CARGO_PKG_VERSION"),
                    option_env!("GITHUB_SHA"),
                    &raw
                )
            )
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
    let summary_text = redact_diagnostic_text(
        &serde_json::to_string_pretty(&summary)
            .map_err(|e| format!("failed to serialize summary: {e}"))?,
    );
    std::fs::write(staging_dir.join("summary.json"), summary_text)
        .map_err(|e| format!("failed to write summary.json: {e}"))?;
    let _ = std::fs::write(
        staging_dir.join("drm_outputs.txt"),
        redact_diagnostic_text(&read_drm_outputs_readonly()),
    );
    let _ = std::fs::write(
        staging_dir.join("decky_inventory.txt"),
        redact_diagnostic_text(&read_decky_inventory_readonly()),
    );
    let _ = std::fs::write(
        staging_dir.join("sway_outputs.txt"),
        run_readonly_cmd_capture("swaymsg", &["-t", "get_outputs"]),
    );
    let _ = std::fs::write(
        staging_dir.join("journal_tail.txt"),
        run_readonly_cmd_capture("journalctl", &["--user", "-n", "200", "--no-pager"]),
    );

    let dest = output_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| staging_parent.join(format!("{staging_name}.tar.gz")));
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create destination directory: {e}"))?;
    }

    let tar_ok = Command::new("/usr/bin/tar")
        .arg("-czf")
        .arg(&dest)
        .arg("-C")
        .arg(&staging_parent)
        .arg(&staging_name)
        .status()
        .is_ok_and(|s| s.success());
    if tar_ok {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Ok(dest);
    }

    let py_ok = Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            "import sys, tarfile; t = tarfile.open(sys.argv[1], 'w:gz'); t.add(sys.argv[2], arcname=sys.argv[3]); t.close()",
        ])
        .arg(&dest)
        .arg(&staging_dir)
        .arg(&staging_name)
        .status()
        .is_ok_and(|s| s.success());
    if py_ok {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Ok(dest);
    }

    // Fallback: return the redacted staging directory itself if neither tar nor python3 is available.
    Ok(staging_dir)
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

    #[test]
    fn shows_only_matching_workflow_and_full_revision() {
        assert_eq!(identity(Some(WORKFLOW), Some(REV)), (REPOSITORY, Some("0123456789ab")));
        for invalid in [
            (Some(WORKFLOW), Some("950ada7")),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456g")),
            (Some(WORKFLOW), Some("0123456789ABCDEF0123456789ABCDEF01234567")),
            (Some(WORKFLOW), Some(ZERO_REV)),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456\n")),
            (Some(WORKFLOW), None),
            (None, Some(REV)),
            (
                Some("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/main"),
                Some(REV),
            ),
            (
                Some("other/repo/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64"),
                Some(REV),
            ),
        ] {
            assert_ne!(identity(invalid.0, invalid.1).0, REPOSITORY);
            assert!(identity(invalid.0, invalid.1).1.is_none());
        }
        assert_ne!(identity(None, None).0, REPOSITORY);
    }

    #[test]
    fn run_and_attempt_are_canonical_positive_counters() {
        let first = run_label(Some("42"), Some("1")).unwrap();
        assert!(first.contains("42"));
        assert_ne!(Some(first), run_label(Some("42"), Some("2")));
        for bad in [None, Some(""), Some("0"), Some("-1"), Some("+4"), Some("04"),
            Some("1 "), Some("1\n"), Some("18446744073709551616")] {
            assert!(run_label(bad, Some("1")).is_none());
            assert!(run_label(Some("42"), bad).is_none());
        }
        assert_eq!(manual_check()[2].1, ARCHIVE);
    }

    #[test]
    fn details_separate_verified_ci_build_from_local_and_untrusted_builds() {
        let ci = details_for("0.9.1", Some(WORKFLOW), Some(REV), Some("42"), Some("3"));
        assert_eq!(ci[0].1, "0.9.1 · 0123456789ab");
        assert!(ci[1].1.starts_with(REPOSITORY));
        assert!(ci[1].1.contains("42"));
        assert!(ci[1].1.contains('3'));

        // Local builds never invent a commit revision or attach spoofed run counters.
        let local = details_for("0.9.1", None, None, Some("42"), Some("1"));
        assert_eq!(local[0].1, "0.9.1");
        assert!(!local[1].1.contains(REPOSITORY));
        assert!(!local[1].1.contains("42"));

        // Mismatched workflows or all-zero SHAs never appear as verified CI builds.
        let untrusted = details_for("0.9.1", Some(WORKFLOW), Some(ZERO_REV), Some("42"), Some("1"));
        assert_eq!(untrusted[0].1, "0.9.1");
        assert!(!untrusted[1].1.contains(REPOSITORY));
        assert!(!untrusted[1].1.contains("42"));
        assert_ne!(local[1].1, untrusted[1].1);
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
