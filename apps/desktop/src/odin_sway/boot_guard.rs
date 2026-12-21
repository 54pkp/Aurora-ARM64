//! Bounded startup failure counter and anti-boot-loop guard for `--odin-sway`.
//!
//! Prevents infinite restart loops when a display manager or login service
//! repeatedly launches a failing Game Mode session, auto-falls back from the
//! private/experimental Sway plan to stock Sway after a first-boot failure,
//! and falls back to a known-good desktop session once consecutive startup
//! failures reach [`MAX_CONSECUTIVE_FAILURES`] within [`FAILURE_WINDOW_SECS`].

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Exit contract with start-aurora-sway: only a current, explicit guard
/// decision can request a desktop fallback (not just any launcher error).
pub(super) const DESKTOP_FALLBACK_EXIT: i32 = 75;

/// Maximum consecutive startup failures before tripping the anti-boot-loop guard.
pub(super) const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// Time window (seconds) in which consecutive startup failures accumulate.
/// Older failures expire automatically so an isolated past crash never blocks boot.
pub(super) const FAILURE_WINDOW_SECS: u64 = 300;

/// Minimum uptime after display ownership is verified to consider a session healthy.
pub(super) const MIN_HEALTHY_UPTIME_SECS: u64 = 15;

const STATE_ENV: &str = "AURORA_SWAY_BOOT_GUARD_STATE";
const MAX_ERROR_LEN: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct BootGuardState {
    pub consecutive_failures: u32,
    pub last_failure_epoch: u64,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub fallback_triggered: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BootDecision {
    /// Proceed with the selected session plan.
    Proceed,
    /// A recent startup failure occurred; skip the experimental/private plan
    /// and launch known-good stock Sway directly.
    FallbackToStock { failures: u32 },
    /// Consecutive startup failures reached the anti-boot-loop threshold;
    /// stop relaunching Sway and fall back to the desktop session.
    FallbackToDesktop { failures: u32, last_error: String },
}

pub(super) fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(super) fn state_path() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os(STATE_ENV).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(override_path);
        if path.is_absolute() {
            return Some(path);
        }
    }
    let state_home = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })?;
    Some(state_home.join("aurora-odin").join("sway-boot-guard.json"))
}

pub(super) fn load(path: &Path) -> BootGuardState {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<BootGuardState>(&bytes) {
            Ok(state) => state,
            Err(e) => {
                eprintln!(
                    "aurora-sway: ignoring corrupt boot guard state {}: {e}",
                    path.display()
                );
                BootGuardState::default()
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => BootGuardState::default(),
        Err(e) => {
            eprintln!(
                "aurora-sway: could not read boot guard state {}: {e}",
                path.display()
            );
            BootGuardState::default()
        }
    }
}

pub(super) fn save(path: &Path, state: &BootGuardState) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("boot guard state path has no parent"))?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
    let tmp = parent.join(format!(".sway-boot-guard.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}

pub(super) fn clear(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        if e.kind() != io::ErrorKind::NotFound {
            eprintln!(
                "aurora-sway: could not clear boot guard state {}: {e}",
                path.display()
            );
        }
    }
}

pub(super) fn evaluate(
    state: &BootGuardState,
    now: u64,
    has_stock_fallback: bool,
) -> BootDecision {
    if state.consecutive_failures == 0
        || now.saturating_sub(state.last_failure_epoch) > FAILURE_WINDOW_SECS
    {
        return BootDecision::Proceed;
    }
    if state.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
        return BootDecision::FallbackToDesktop {
            failures: state.consecutive_failures,
            last_error: state.last_error.clone(),
        };
    }
    if has_stock_fallback {
        return BootDecision::FallbackToStock {
            failures: state.consecutive_failures,
        };
    }
    BootDecision::Proceed
}

fn sanitize_error(error: &str) -> String {
    let cleaned: String = error
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() > MAX_ERROR_LEN {
        trimmed.chars().take(MAX_ERROR_LEN).collect()
    } else {
        trimmed
    }
}

/// Record a startup failure. Returns `true` if the anti-boot-loop threshold is now reached.
pub(super) fn record_failure(state: &mut BootGuardState, now: u64, error: &str) -> bool {
    if state.consecutive_failures > 0
        && now.saturating_sub(state.last_failure_epoch) > FAILURE_WINDOW_SECS
    {
        state.consecutive_failures = 0;
        state.fallback_triggered = false;
    }
    state.consecutive_failures = state.consecutive_failures.saturating_add(1);
    state.last_failure_epoch = now;
    state.last_error = sanitize_error(error);
    state.fallback_triggered = state.consecutive_failures >= MAX_CONSECUTIVE_FAILURES;
    state.fallback_triggered
}

pub(super) fn record_healthy(state: &mut BootGuardState) {
    *state = BootGuardState::default();
}

pub(super) fn is_healthy_session(outcome_ok: bool, uptime: Duration) -> bool {
    outcome_ok || uptime >= Duration::from_secs(MIN_HEALTHY_UPTIME_SECS)
}

pub(super) fn fallback_message(failures: u32, last_error: &str, path: Option<&Path>) -> String {
    let reason = if last_error.is_empty() {
        "unknown startup failure"
    } else {
        last_error
    };
    let hint = match path {
        Some(p) => format!(
            "After resolving the issue, clear {} or wait for the guard window to expire before retrying `start-aurora-sway --drm --stock`.",
            p.display()
        ),
        None => "Launch with `start-aurora-sway --drm --stock` after resolving the issue.".into(),
    };
    format!(
        "aurora-sway: anti-boot-loop guard tripped after {failures} consecutive startup failure(s) \
         (last: {reason}); falling back to desktop session. {hint}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_boot_failure_falls_back_to_stock_and_bounded_failures_trip_desktop_fallback() {
        let mut state = BootGuardState::default();
        let t0 = 1_700_000_000;

        // Clean initial boot proceeds normally.
        assert_eq!(evaluate(&state, t0, true), BootDecision::Proceed);

        // First startup failure -> next boot auto-falls back to stock Sway.
        assert!(!record_failure(&mut state, t0 + 1, "Sway exited during startup: exit status: 1"));
        assert_eq!(state.consecutive_failures, 1);
        assert!(!state.fallback_triggered);
        assert_eq!(
            evaluate(&state, t0 + 5, true),
            BootDecision::FallbackToStock { failures: 1 }
        );
        // When already on stock (no further stock fallback), still allows bounded retries.
        assert_eq!(evaluate(&state, t0 + 5, false), BootDecision::Proceed);

        // Second failure -> still below MAX_CONSECUTIVE_FAILURES (3).
        assert!(!record_failure(&mut state, t0 + 10, "DRM open failed"));
        assert_eq!(state.consecutive_failures, 2);
        assert!(!state.fallback_triggered);
        assert_eq!(
            evaluate(&state, t0 + 12, true),
            BootDecision::FallbackToStock { failures: 2 }
        );

        // Third consecutive failure within window trips anti-boot-loop desktop fallback.
        assert!(record_failure(&mut state, t0 + 20, "Aurora ended with exit status: 139"));
        assert_eq!(state.consecutive_failures, MAX_CONSECUTIVE_FAILURES);
        assert!(state.fallback_triggered);
        assert_eq!(
            evaluate(&state, t0 + 25, true),
            BootDecision::FallbackToDesktop {
                failures: 3,
                last_error: "Aurora ended with exit status: 139".into(),
            }
        );
        assert_eq!(
            evaluate(&state, t0 + 25, false),
            BootDecision::FallbackToDesktop {
                failures: 3,
                last_error: "Aurora ended with exit status: 139".into(),
            }
        );

        // Actionable fallback message includes failure count, last error, and recovery hint.
        let msg = fallback_message(
            state.consecutive_failures,
            &state.last_error,
            Some(Path::new("/tmp/sway-boot-guard.json")),
        );
        assert!(msg.contains("anti-boot-loop guard tripped after 3 consecutive startup failure(s)"));
        assert!(msg.contains("Aurora ended with exit status: 139"));
        assert!(msg.contains("--stock"));
        assert!(msg.contains("/tmp/sway-boot-guard.json"));
    }

    #[test]
    fn expired_failure_window_and_healthy_session_reset_counter() {
        let mut state = BootGuardState::default();
        let t0 = 1_700_000_000;
        for i in 0..MAX_CONSECUTIVE_FAILURES {
            record_failure(&mut state, t0 + i as u64, "crash");
        }
        assert!(state.fallback_triggered);

        // After FAILURE_WINDOW_SECS has elapsed, preflight allows boot again.
        let after_window = t0 + FAILURE_WINDOW_SECS + 10;
        assert_eq!(evaluate(&state, after_window, true), BootDecision::Proceed);

        // A new failure after the window starts fresh at 1 rather than staying tripped.
        assert!(!record_failure(&mut state, after_window, "transient"));
        assert_eq!(state.consecutive_failures, 1);
        assert!(!state.fallback_triggered);

        // Healthy session resets everything.
        assert!(is_healthy_session(true, Duration::from_secs(0)));
        assert!(is_healthy_session(false, Duration::from_secs(MIN_HEALTHY_UPTIME_SECS)));
        assert!(!is_healthy_session(false, Duration::from_secs(MIN_HEALTHY_UPTIME_SECS - 1)));
        record_healthy(&mut state);
        assert_eq!(state, BootGuardState::default());
    }

    #[test]
    fn state_persists_atomically_and_tolerates_missing_or_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aurora-odin").join("sway-boot-guard.json");

        assert_eq!(load(&path), BootGuardState::default());

        let mut state = BootGuardState::default();
        record_failure(&mut state, 42_000, "line1\n\tline2");
        save(&path, &state).unwrap();
        let reloaded = load(&path);
        assert_eq!(reloaded.consecutive_failures, 1);
        assert_eq!(reloaded.last_failure_epoch, 42_000);
        assert_eq!(reloaded.last_error, "line1 line2");

        clear(&path);
        assert!(!path.exists());

        fs::write(&path, b"{corrupt").unwrap();
        assert_eq!(load(&path), BootGuardState::default());
    }
}
