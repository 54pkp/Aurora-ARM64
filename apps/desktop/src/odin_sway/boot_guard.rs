//! Bounded startup failure counter and anti-boot-loop guard for `--odin-sway`.
//!
//! Prevents infinite restart loops when a display manager or login service
//! repeatedly launches a failing Game Mode session, auto-falls back from the
//! private/experimental Sway plan to stock Sway after a first-boot failure,
//! and falls back to a known-good desktop session once consecutive startup
//! failures reach [`MAX_CONSECUTIVE_FAILURES`] within [`FAILURE_WINDOW_SECS`].

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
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
// A counter plus the bounded diagnostic fits comfortably within this limit.
const MAX_STATE_BYTES: u64 = 4096;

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
        return valid_location(&path).then_some(path);
    }
    let state_home = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })?;
    let path = state_home.join("aurora-odin").join("sway-boot-guard.json");
    valid_location(&path).then_some(path)
}

fn valid_location(path: &Path) -> bool {
    path.is_absolute() && path.file_name().is_some()
        && !path.components().any(|c| matches!(c, std::path::Component::ParentDir))
}

// Never route fallback from a writable, foreign or linked state record. The
// directory chain may include root's sticky /tmp, but the final parent must
// be owned by this user and not group/world-writable.
fn validate_location(path: &Path, create: bool) -> io::Result<&Path> {
    let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "untrusted boot guard location");
    if !valid_location(path) { return Err(denied()); }
    let parent = path.parent().ok_or_else(denied)?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        let meta = match fs::symlink_metadata(&current) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match fs::DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                fs::symlink_metadata(&current)?
            }
            other => other?,
        };
        let root_sticky_ancestor = current != parent && meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        if !meta.is_dir() || (meta.uid() != uid && meta.uid() != 0)
            || (meta.mode() & 0o022 != 0 && !root_sticky_ancestor)
            || (current == parent && meta.uid() != uid) { return Err(denied()); }
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if !trusted_record(&meta, uid) => return Err(denied()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Ok(parent)
}

fn trusted_record(info: &fs::Metadata, uid: u32) -> bool {
    info.is_file() && info.uid() == uid && info.nlink() == 1 && info.mode() & 0o022 == 0
}

pub(super) fn load(path: &Path) -> BootGuardState {
    // A damaged update must not block session startup on a FIFO or allocate
    // from an unbounded record. Read only the published, regular state file.
    let bytes = (|| -> io::Result<Vec<u8>> {
        validate_location(path, false)?;
        let file = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
        let info = file.metadata()?;
        // Recheck the descriptor, not only the pathname inspected before open.
        if !trusted_record(&info, unsafe { libc::geteuid() }) || info.len() > MAX_STATE_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid boot guard record"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "boot guard record grew"));
        }
        Ok(bytes)
    })();
    match bytes {
        Ok(bytes) => match serde_json::from_slice::<BootGuardState>(&bytes) {
            Ok(mut state) => {
                state.last_error = sanitize_error(&state.last_error);
                state
            },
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
    let parent = validate_location(path, true)?;
    let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
    // Exclusive, mode-0600 temp file. An old PID's file (or link) cannot
    // block a future boot or redirect the counter write.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    // Sync the directory entry as well as the bytes: an update interrupted
    // after rename must not silently discard the newest failure receipt.
    fs::File::open(parent)?.sync_all()
}

pub(super) fn clear(path: &Path) {
    let result = validate_location(path, false).and_then(|parent| {
        fs::remove_file(path)?;
        fs::File::open(parent)?.sync_all()
    });
    if let Err(e) = result {
        if e.kind() != io::ErrorKind::NotFound {
            eprintln!(
                "aurora-sway: could not clear boot guard state {}: {e}",
                path.display()
            );
        }
    }
}

// A stale future timestamp after an RTC correction must not pin fallback
// indefinitely. Both the decision and the next recorded failure use this rule.
fn recent_failure(state: &BootGuardState, now: u64) -> bool {
    state.consecutive_failures > 0
        && now.checked_sub(state.last_failure_epoch).is_some_and(|age| age <= FAILURE_WINDOW_SECS)
}

pub(super) fn evaluate(
    state: &BootGuardState,
    now: u64,
    has_stock_fallback: bool,
) -> BootDecision {
    if !recent_failure(state, now) {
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
    if !recent_failure(state, now) {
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

    // Keep this fixture runnable directly with a POSIX shell on a build host
    // that cannot run the Linux Rust test binary.
    const PACKAGED_HANDOFF_FIXTURE: &str = r#"set -eu
# Sandboxed integration: fake both session drivers, the desktop and the vendor
# executable. No display, D-Bus, device node, service, real logout or cargo.
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK I3SOCK GAMESCOPE_WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS AURORA_ISOLATED_PROBE AURORA_DESKTOP_FALLBACK_ACTIVE AURORA_SESSION_HANDOFF
bundle="$PWD/bundle with spaces %F"; export bundle
export HOME="$PWD/home"
game_entry="$HOME/Desktop/aurora-return-game.desktop"
vendor_entry="$HOME/Desktop/Return.desktop"
export game_entry vendor_entry
mkdir -p "$bundle/libexec" "$PWD/runtime" "$HOME/Desktop"
chmod 700 "$PWD/runtime" "$HOME/Desktop"
# A byte-for-byte sentinel, including a NUL and a missing final newline.
printf 'vendor-owned\n\000keep this' > "$HOME/vendor.original"
cp -- "$HOME/vendor.original" "$vendor_entry"
printf 'already owned by user\n\000do not replace' > "$HOME/game.original"
vendor_identity=$(stat -c '%d:%i:%a' -- "$vendor_entry")
export XDG_SESSION_ID=fixture XDG_RUNTIME_DIR="$PWD/runtime" log="$PWD/log"
export AURORA_DESKTOP_FALLBACK="$bundle/plasma" AURORA_OFFICIAL_STEAM_SESSION="$bundle/steam"
cp "$1/launch-aurora" "$1/start-aurora-sway" "$bundle/"
: > "$bundle/libexec/odin3-shell-graphics"
cat > "$bundle/aurora" <<'MOCK'
#!/bin/sh
set -eu
[ "$1:$2" = --odin-sway:--drm ]
echo aurora >> "$log"
if [ "$scenario" = roundtrip ] && [ "$(grep -c '^aurora$' "$log")" -gt 1 ]; then
  [ ! -e "$game_entry" ] && [ ! -L "$game_entry" ]
fi
case "$scenario" in
  guard) exit 75 ;;
  clean) exit 0 ;;
  *) if [ "$(grep -c '^aurora$' "$log")" -eq 1 ]; then
       "$bundle/launch-aurora" --switch-to-desktop
       # No overwrite by a duplicate or a wrong-phase choice.
       if "$bundle/launch-aurora" --switch-to-desktop 2>/dev/null; then exit 91; fi
       if "$bundle/launch-aurora" --return-to-official-steam 2>/dev/null; then exit 92; fi
       if [ "$scenario" = cancelled ]; then "$bundle/launch-aurora" --cancel-session-switch; fi
       if [ "$scenario" = crash ]; then exit 42; fi
     fi ;;
esac
MOCK
cat > "$bundle/start-aurora-wayland" <<'MOCK'
#!/bin/sh
[ "$1" = --managed-drm ] || exit 93
exec "$bundle/aurora" --odin-sway --drm
MOCK
cat > "$bundle/plasma" <<'MOCK'
#!/bin/sh
set -eu
[ "$AURORA_DESKTOP_FALLBACK_ACTIVE" = 1 ]
desk="$AURORA_SESSION_HANDOFF/menu/applications"
grep -F -- "--return-to-game-mode \"$AURORA_SESSION_HANDOFF\"" "$desk/aurora-return-game.desktop" > /dev/null
grep -F -- "--return-to-official-steam \"$AURORA_SESSION_HANDOFF\"" "$desk/aurora-return-steam.desktop" > /dev/null
[ "${XDG_DATA_DIRS%%:*}" = "$AURORA_SESSION_HANDOFF/menu" ]
cmp -- "$HOME/vendor.original" "$vendor_entry"
case "$scenario" in
  preexisting)
    cmp -- "$HOME/game.original" "$game_entry"
    [ "$(stat -c '%d:%i:%a' -- "$game_entry")" = "$game_identity" ] ;;
  *)
    [ -f "$game_entry" ] && [ ! -L "$game_entry" ]
    [ "$(stat -c %a -- "$game_entry")" = 700 ]
    cmp -- "$desk/aurora-return-game.desktop" "$game_entry"
    grep -Fqx 'Name[zh_CN]=返回游戏模式 (Aurora)' "$game_entry"
    grep -Fqx 'Name[zh_CN]=返回官方 Steam' "$desk/aurora-return-steam.desktop"
    grep -Fqx 'Name[zh_CN]=取消待执行的模式切换' "$desk/aurora-cancel-switch.desktop"
    grep -Fqx 'Icon=applications-games' "$game_entry"
    grep -Fqx 'Categories=Game;System;' "$game_entry"
    grep -Fqx 'StartupNotify=false' "$game_entry"
    # A literal % in the bundle path must never become an Exec field code.
    grep -Fqx "Exec=\"${bundle% %F} %%F/launch-aurora\" --return-to-game-mode \"$AURORA_SESSION_HANDOFF\"" "$game_entry"
    ;;
esac
echo plasma >> "$log"
case "$scenario" in
  plasma-crash) exit 43 ;;
  replaced)
    cp -- "$HOME/game.original" "$HOME/replacement"
    mv -f -- "$HOME/replacement" "$game_entry" ;;
  roundtrip|preexisting) "$bundle/launch-aurora" --return-to-game-mode "$AURORA_SESSION_HANDOFF" ;;
  steam) "$bundle/launch-aurora" --return-to-official-steam ;;
esac
MOCK
printf '%s\n' '#!/bin/sh' 'echo steam >> "$log"' > "$bundle/steam"
chmod +x "$bundle"/aurora "$bundle"/plasma "$bundle"/steam "$bundle"/launch-aurora "$bundle"/start-aurora-*
for driver in sway kwin; do
  for scenario in roundtrip preexisting replaced plasma-crash unavailable cancelled crash clean steam guard; do
    export scenario
    [ "$driver:$scenario" != kwin:guard ] || continue
    if [ "$scenario" = preexisting ]; then
      cp -- "$HOME/game.original" "$game_entry"
      game_identity=$(stat -c '%d:%i:%a' -- "$game_entry"); export game_identity
    fi
    export AURORA_DESKTOP_FALLBACK="$bundle/plasma"
    if [ "$scenario" = unavailable ]; then export AURORA_DESKTOP_FALLBACK="$bundle/no-plasma"; fi
    : > "$log"
    status=0
    if [ "$driver" = sway ]; then "$bundle/start-aurora-sway" --drm || status=$?;
    else "$bundle/launch-aurora" --manage-session kwin --drm || status=$?; fi
    case "$scenario" in
      roundtrip|preexisting) expected='aurora plasma aurora '; code=0 ;;
      replaced) expected='aurora plasma '; code=0 ;;
      plasma-crash) expected='aurora plasma '; code=43 ;;
      unavailable) expected='aurora '; code=75 ;;
      cancelled|clean) expected='aurora '; code=0 ;;
      crash) expected='aurora '; code=42 ;;
      steam) expected='aurora plasma steam '; code=0 ;;
      guard) expected='aurora plasma '; code=0 ;;
    esac
    test "$status:$(tr '\n' ' ' < "$log")" = "$code:$expected"
    cmp -- "$HOME/vendor.original" "$vendor_entry"
    [ "$(stat -c '%d:%i:%a' -- "$vendor_entry")" = "$vendor_identity" ]
    case "$scenario" in
      preexisting|replaced)
        cmp -- "$HOME/game.original" "$game_entry"
        if [ "$scenario" = preexisting ]; then
          [ "$(stat -c '%d:%i:%a' -- "$game_entry")" = "$game_identity" ]
        fi
        rm -- "$game_entry" ;; # Test setup only; the launcher must have left it.
      *) [ ! -e "$game_entry" ] && [ ! -L "$game_entry" ] ;;
    esac
    set -- "$HOME/Desktop"/.aurora-return.*; [ ! -e "$1" ]
    set -- "$XDG_RUNTIME_DIR"/aurora-return.*; [ ! -e "$1" ]
    printf 'ok %s/%s\n' "$driver" "$scenario"
  done
done
: > "$log"
if DISPLAY=:fixture "$bundle/start-aurora-sway" --drm; then exit 94; fi
if AURORA_ISOLATED_PROBE=1 "$bundle/start-aurora-sway" --drm; then exit 95; fi
if "$bundle/launch-aurora" --return-to-game-mode "$XDG_RUNTIME_DIR"; then exit 96; fi
[ ! -s "$log" ]; echo 'ok live-seat, probe, foreign marker denied'
"#;

    #[test]
    fn packaged_session_owner_obeys_explicit_handoffs_and_never_replaces_a_live_seat() {
        let dir = tempfile::tempdir().unwrap();
        let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/odin3");
        let output = std::process::Command::new("sh")
            .args(["-c", PACKAGED_HANDOFF_FIXTURE, "handoff-fixture"])
            .arg(packaging).current_dir(dir.path()).output().unwrap();
        assert!(
            output.status.success(),
            "handoff fixture failed ({}): stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }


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
    fn persisted_three_failures_then_healthy_session_starts_a_new_streak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guard.json");
        for launch in 1..=3 {
            let mut state = load(&path);
            assert_eq!(record_failure(&mut state, 100 + launch, "startup"), launch == 3);
            save(&path, &state).unwrap();
        }
        assert!(matches!(evaluate(&load(&path), 104, false),
            BootDecision::FallbackToDesktop { failures: 3, .. }));
        clear(&path);
        let mut fresh = load(&path);
        assert_eq!(evaluate(&fresh, 105, false), BootDecision::Proceed);
        assert!(!record_failure(&mut fresh, 106, "new failure"));
        assert_eq!(fresh.consecutive_failures, 1);
    }

    #[test]
    fn clock_rollback_restarts_a_streak_and_window_boundary_is_inclusive() {
        let mut s = BootGuardState::default();
        for _ in 0..MAX_CONSECUTIVE_FAILURES { record_failure(&mut s, 5_000, "interrupted"); }
        assert!(matches!(evaluate(&s, 5_000 + FAILURE_WINDOW_SECS, false),
            BootDecision::FallbackToDesktop { .. }));
        assert_eq!(evaluate(&s, 4_999, true), BootDecision::Proceed);
        assert!(!record_failure(&mut s, 4_999, "new clock"));
        assert_eq!(s.consecutive_failures, 1);
    }

    #[test]
    fn interrupted_unpublished_update_preserves_last_committed_record() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("guard.json");
        let mut last = BootGuardState::default();
        record_failure(&mut last, 12, "previous");
        save(&path, &last).unwrap();
        // A crash before publish leaves an unrelated incomplete sibling.
        fs::write(tmp.path().join(".incomplete"), b"{").unwrap();
        assert_eq!(load(&path), last);
        record_failure(&mut last, 13, "again");
        save(&path, &last).unwrap();
        assert_eq!(load(&path), last);
        let alias = tmp.path().join("not-a-record");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert_eq!(load(&alias), BootGuardState::default());
        fs::write(&path, vec![b' '; MAX_STATE_BYTES as usize + 1]).unwrap();
        assert_eq!(load(&path), BootGuardState::default());
    }

    #[test]
    fn foreign_evidence_and_linked_records_do_not_drive_or_clear_fallback() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guard.json");
        let mut state = BootGuardState::default();
        for i in 0..MAX_CONSECUTIVE_FAILURES { record_failure(&mut state, 100 + u64::from(i), "fixture"); }
        save(&path, &state).unwrap();
        let mirror = dir.path().join("mirror");
        fs::hard_link(&path, &mirror).unwrap();
        assert_eq!(evaluate(&load(&path), 105, true), BootDecision::Proceed);
        assert!(save(&path, &state).is_err());
        clear(&path);
        assert!(path.exists() && mirror.exists());
        fs::remove_file(&mirror).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(load(&path), BootGuardState::default());
        clear(&path);
        assert!(path.exists());
        let link = dir.path().join("linked-dir");
        symlink(dir.path(), &link).unwrap();
        assert!(save(&link.join("new.json"), &state).is_err());
        assert!(!dir.path().join("new.json").exists());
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
