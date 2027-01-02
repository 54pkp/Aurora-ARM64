//! Cold-boot 08:00 CST clock recovery, plain-HTTP `Date` skew probe, and
//! persisted UTC anchor guard (`ClockGuard` / `clock_anchor.json`).
//!
//! On Odin 3 handhelds where `rtc_pm8xxx` is a loadable kernel module, a cold
//! boot after PMIC RTC reset causes `systemd` to advance the system clock to
//! its built-in epoch (`2026-10-18T00:00:00Z` / Oct 18 08:00 CST), ~60 days
//! behind real time. Aurora starts at `t+8s` and immediately hits TLS
//! `CERT_NOT_YET_VALID` failures against Steam and web endpoints.
//!
//! This module is the single authoritative owner for:
//! - Cold-boot epoch detection & monotonic `clock_anchor.json` persistence (`ClockGuard`).
//! - Pure-Rust plain-HTTP `Date:` header parsing (RFC 2822 / IMF-fixdate, zero extra crates).
//! - Monotonic-vs-wall clock-jump detection with multi-step debouncing.
//! - Shell-free Linux NTP recovery ladder commands (`chronyc` + `busctl`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Built-in `systemd` epoch observed in Odin 3 `journalctl -b -8/-9`:
/// `Sun 2026-10-18 00:00:00 UTC` (`2026-10-18 08:00:00 CST` in Asia/Shanghai).
pub(crate) const SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC: u64 = 1_792_281_600;

/// Default wall-clock skew threshold (seconds) above which HTTP `Date` skew is
/// treated as actionable.
pub(crate) const DEFAULT_CLOCK_SKEW_THRESHOLD_SECS: u64 = 120;

/// Default wall-clock forward jump threshold (seconds) relative to elapsed
/// monotonic time that signals an NTP step requiring reconnect.
pub(crate) const DEFAULT_CLOCK_JUMP_THRESHOLD_SECS: u64 = 60;

/// Default multi-step clock jump debounce window (milliseconds).
pub(crate) const DEFAULT_JUMP_DEBOUNCE_MS: u64 = 5_000;

/// Strict upper bound on plain-HTTP date probe timeout (3 seconds).
pub(crate) const MAX_HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Minimum allowed plain-HTTP date probe timeout when clamping caller input.
#[cfg(test)]
pub(crate) const MIN_HTTP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Trusted non-TLS endpoints whose HTTP `Date:` response header can be probed
/// even when the local clock is months behind and TLS verification fails.
pub(crate) const TRUSTED_PLAIN_HTTP_DATE_ENDPOINTS: [&str; 2] = [
    "http://fedoraproject.org/static/hotspot.txt",
    "http://connectivitycheck.gstatic.com/generate_204",
];

/// Minimum sane UTC timestamp (`2025-01-01T00:00:00Z`).
/// Any system clock reading earlier than this is treated as an uninitialized
/// or cold-boot-reset RTC.
pub const BUILD_FLOOR_UTC_SECS: u64 = 1_735_689_600;

/// Maximum sane UTC timestamp (`2100-01-01T00:00:00Z`) accepted when persisting
/// or loading `clock_anchor.json`.
pub const MAX_SANE_ANCHOR_UTC_SECS: u64 = 4_102_444_800;

/// Allowed backward jitter against the persisted anchor before flagging
/// [`ClockDiagnosis::ClockBehindAnchor`].
pub const ANCHOR_BACKWARD_TOLERANCE_SECS: u64 = 60;

/// Allowed drift against a network HTTP `Date` header before flagging
/// [`ClockDiagnosis::ClockSkewedVsNetwork`].
pub const NETWORK_SKEW_TOLERANCE_SECS: u64 = 180;

/// Default filename for Aurora's persisted UTC clock anchor.
pub const CLOCK_ANCHOR_FILENAME: &str = "clock_anchor.json";

/// User-facing Simplified Chinese explanation for clock-sync recovery.
pub const CLOCK_RECOVERY_MSG_ZH_CN: &str =
    "系统时间异常（可能为冷启动重置），导致 HTTPS/Steam 联网失败；点击同步网络时间恢复。";

/// User-facing English explanation for clock-sync recovery.
pub const CLOCK_RECOVERY_MSG_EN: &str =
    "System clock is out of sync (possible cold-boot RTC reset), causing HTTPS/Steam connectivity to fail; click Sync Network Time to recover.";

/// Current state of the cold-boot clock recovery state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClockRecoveryStatus {
    #[default]
    Synced,
    ColdBootEpochDetected {
        #[cfg(test)]
        local_utc: u64,
        #[cfg(test)]
        anchor_utc: u64,
    },
    SkewDetectedViaHttpDate {
        #[cfg(test)]
        local_utc: u64,
        #[cfg(test)]
        network_utc: u64,
        /// Signed offset `network_utc - local_utc` in seconds (positive when
        /// the local clock is behind network time).
        delta_secs: i64,
    },
    TlsErrorSuspectsClockSkew,
    SyncInProgress,
}

impl ClockRecoveryStatus {
    /// True when the clock is believed to be synced with no pending reconnect.
    pub(crate) const fn is_synced(self) -> bool {
        matches!(self, Self::Synced)
    }

    /// True when NTP recovery should be triggered or is suspected needed.
    pub(crate) const fn needs_recovery(self) -> bool {
        matches!(
            self,
            Self::ColdBootEpochDetected { .. }
                | Self::SkewDetectedViaHttpDate { .. }
                | Self::TlsErrorSuspectsClockSkew
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockSyncFailure {
    WakeChanged,
    BelowAnchor,
    HttpDateSkew,
    NtpNotConfirmed,
    NoTimeSource,
    WorkerUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockSyncSuccess {
    Stepped(i64),
    HttpDateAligned,
}

/// The synchronous command exit status is not a time-synchronization receipt.
/// Use measured wall time versus monotonic elapsed, or a fresh aligned HTTP Date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockSyncEvidence {
    pub(crate) end_wake_epoch: u64,
    pub(crate) before_utc: u64,
    pub(crate) after_utc: u64,
    pub(crate) elapsed_secs: u64,
    pub(crate) http_utc: Option<u64>,
    pub(crate) ntp_command_ok: bool,
}

pub(crate) struct ClockSyncAttempt {
    pub(crate) wake_epoch: u64,
    pub(crate) anchor: u64,
    pub(crate) previous_status: ClockRecoveryStatus,
    pub(crate) rx: std::sync::mpsc::Receiver<Result<ClockSyncEvidence, ClockSyncFailure>>,
}

pub(crate) fn measured_clock_step(before_utc: u64, after_utc: u64, elapsed_secs: u64) -> u64 {
    let delta = i128::from(after_utc) - i128::from(before_utc) - i128::from(elapsed_secs);
    u64::try_from(delta.unsigned_abs()).unwrap_or(u64::MAX)
}

pub(crate) fn clock_sync_wall_valid(wall_utc: u64, anchor: u64) -> bool {
    wall_utc >= BUILD_FLOOR_UTC_SECS
        && wall_utc.saturating_add(DEFAULT_CLOCK_SKEW_THRESHOLD_SECS) >= anchor
}

pub(crate) fn classify_clock_sync(
    start_wake_epoch: u64,
    current_wake_epoch: u64,
    anchor: u64,
    evidence: Result<ClockSyncEvidence, ClockSyncFailure>,
) -> Result<ClockSyncSuccess, ClockSyncFailure> {
    use ClockSyncFailure as Failure;
    if current_wake_epoch != start_wake_epoch { return Err(Failure::WakeChanged); }
    let evidence = evidence?;
    if evidence.end_wake_epoch != start_wake_epoch { return Err(Failure::WakeChanged); }
    if !clock_sync_wall_valid(evidence.after_utc, anchor) { return Err(Failure::BelowAnchor); }
    if evidence.http_utc.is_some_and(|net| net.abs_diff(evidence.after_utc) > DEFAULT_CLOCK_JUMP_THRESHOLD_SECS) {
        return Err(Failure::HttpDateSkew);
    }
    let step = measured_clock_step(evidence.before_utc, evidence.after_utc, evidence.elapsed_secs);
    // A manual wall-clock change can happen while every recovery command
    // fails, even in the same wake. A measured step alone is not proof that
    // an attempt recovered time; require a successful command or aligned Date.
    if step > DEFAULT_CLOCK_JUMP_THRESHOLD_SECS
        && (evidence.ntp_command_ok || evidence.http_utc.is_some())
    {
        return Ok(ClockSyncSuccess::Stepped(i64::try_from(step).unwrap_or(i64::MAX)));
    }
    if evidence.http_utc.is_some() { return Ok(ClockSyncSuccess::HttpDateAligned); }
    Err(if evidence.ntp_command_ok { Failure::NtpNotConfirmed } else { Failure::NoTimeSource })
}

/// Compare the local UTC timestamp against a known-good monotonic anchor
/// (e.g. build timestamp or last-known-good persisted UTC timestamp).
pub(crate) fn detect_cold_boot_epoch(
    local_utc: u64,
    anchor_utc: u64,
    tolerance_secs: u64,
) -> ClockRecoveryStatus {
    if local_utc.saturating_add(tolerance_secs) < anchor_utc {
        ClockRecoveryStatus::ColdBootEpochDetected {
            #[cfg(test)]
            local_utc,
            #[cfg(test)]
            anchor_utc,
        }
    } else {
        ClockRecoveryStatus::Synced
    }
}

/// Compare the local UTC timestamp against a `Date:` header timestamp obtained
/// from a plain-HTTP probe.
pub(crate) fn assess_http_date_skew(
    local_utc: u64,
    network_utc: u64,
    max_allowed_skew_secs: u64,
) -> ClockRecoveryStatus {
    let delta_i128 = i128::from(network_utc) - i128::from(local_utc);
    let delta_secs = delta_i128.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    if delta_secs.unsigned_abs() > max_allowed_skew_secs {
        ClockRecoveryStatus::SkewDetectedViaHttpDate {
            #[cfg(test)]
            local_utc,
            #[cfg(test)]
            network_utc,
            delta_secs,
        }
    } else {
        ClockRecoveryStatus::Synced
    }
}

/// Classify whether a TLS / HTTPS error string indicates a certificate
/// validity-window failure likely caused by system clock skew.
pub(crate) fn is_tls_clock_skew_error(err_msg: &str) -> bool {
    let trimmed = err_msg.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();

    const DIRECT_MARKERS: [&str; 16] = [
        "notvalidyet",
        "notyetvalid",
        "cert_not_yet_valid",
        "cert_has_expired",
        "cert_expired",
        "cert_e_expired",
        "cert_date_invalid",
        "err_cert_date_invalid",
        "sec_e_cert_expired",
        "certificate is not yet valid",
        "certificate not yet valid",
        "certificate is not valid yet",
        "certificate not valid yet",
        "certificate has expired",
        "certificate expired",
        "certificateerror::expired",
    ];
    if DIRECT_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    if lower == "expired"
        || lower.starts_with("expired ")
        || lower.starts_with("expired{")
        || lower.starts_with("expired(")
    {
        return true;
    }

    if lower.contains("expired") {
        const TLS_CONTEXT_MARKERS: [&str; 10] = [
            "cert",
            "tls",
            "ssl",
            "x509",
            "rustls",
            "openssl",
            "webpki",
            "handshake",
            "invalid peer",
            "reqwest",
        ];
        if TLS_CONTEXT_MARKERS.iter().any(|ctx| lower.contains(ctx)) {
            return true;
        }
    }

    false
}

/// Minimum interval before a read-only clock diagnostic refreshes on the same wake.
pub(crate) const CLOCK_READBACK_REFRESH_AFTER: Duration = Duration::from_secs(15);

/// Maximum age of a read-only clock diagnostic proof (shared or private).
pub(crate) const CLOCK_READBACK_MAX_AGE: Duration = Duration::from_secs(20);

/// Maximum duration a single local `timedatectl` probe may take to count as fresh.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const CLOCK_READBACK_READ_WINDOW: Duration = Duration::from_secs(4);

/// Read-only clock diagnostic measurement carrying its internal generation
/// and actual sampling start time so same-value refreshes remain distinct from
/// pre-step readings and expire cleanly after [`CLOCK_READBACK_MAX_AGE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClockReadbackWitness {
    pub(crate) generation: u64,
    pub(crate) sampled_at: std::time::Instant,
    pub(crate) value: (bool, String),
}

impl ClockReadbackWitness {
    pub(crate) fn fresh_at(&self, now: std::time::Instant) -> bool {
        now.checked_duration_since(self.sampled_at)
            .is_some_and(|age| age < CLOCK_READBACK_MAX_AGE)
    }

    pub(crate) fn stamp(&self) -> (u64, std::time::Instant) {
        (self.generation, self.sampled_at)
    }
}

// Read-only clock diagnostics have their own generation: a real time correction
// is not a suspend, and must not synthesize a game/network/pad wake.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) mod wake_readback {
    use super::{
        CLOCK_READBACK_MAX_AGE as MAX_AGE, CLOCK_READBACK_READ_WINDOW as READ_WINDOW,
        CLOCK_READBACK_REFRESH_AFTER as REFRESH_AFTER, ClockReadbackWitness,
    };
    use std::time::Instant;

    #[derive(Default)]
    struct Cache {
        wake_epoch: u64,
        generation: u64,
        running: bool,
        requested: bool,
        followup_used: bool,
        churn_backoff_at: Option<Instant>,
        completed_at: Option<Instant>,
        started_at: Option<Instant>,
        snapshot: Option<(bool, String)>,
    }

    impl Cache {
        fn invalidate(&mut self, wake_epoch: u64, clock_step: bool) -> bool {
            if self.wake_epoch == wake_epoch && !clock_step {
                return false;
            }
            self.wake_epoch = wake_epoch;
            self.generation = self.generation.wrapping_add(1);
            self.completed_at = None;
            self.snapshot = None;
            true
        }

        fn poll(&mut self, wake_epoch: u64, clock_step: bool, now: Instant) -> Option<u64> {
            let invalidated = self.invalidate(wake_epoch, clock_step);
            let requested = std::mem::take(&mut self.requested);
            let due = self
                .completed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= REFRESH_AFTER);
            if self.running {
                return None;
            }
            // Do not let invalidations bypass backoff after repeated retirement.
            // They still advance generation, so no pre-wake proof survives.
            if self.churn_backoff_at.is_some_and(|at| {
                now.saturating_duration_since(at) < REFRESH_AFTER
            }) {
                return None;
            }
            self.churn_backoff_at = None;
            if !(invalidated || requested && due) {
                return None;
            }
            self.running = true;
            self.followup_used = false;
            self.started_at = Some(now);
            Some(self.generation)
        }

        fn request_witness(&mut self, wake_epoch: u64, now: Instant) -> Option<ClockReadbackWitness> {
            self.requested = true;
            let sampled_at = self.completed_at.filter(|at| {
                now.checked_duration_since(*at)
                    .is_some_and(|age| age < MAX_AGE)
            })?;
            if self.wake_epoch == wake_epoch {
                self.snapshot.clone().map(|value| ClockReadbackWitness {
                    generation: self.generation,
                    sampled_at,
                    value,
                })
            } else {
                None
            }
        }

        fn request_snapshot(&mut self, wake_epoch: u64, now: Instant) -> Option<(bool, String)> {
            self.request_witness(wake_epoch, now).map(|witness| witness.value)
        }

        // Only the newest generation may publish. Coalesce any intervening
        // wakes/steps into one follow-up on the same worker.
        fn finish(
            &mut self,
            ticket: u64,
            value: Option<(bool, String)>,
            now: Instant,
        ) -> Option<u64> {
            if ticket != self.generation {
                if !self.followup_used {
                    self.followup_used = true;
                    self.started_at = Some(now);
                    return Some(self.generation);
                }
                // A second retirement exhausts this worker's immediate retry.
                // Release it without publishing a stale result. The next read
                // requires a fresh request or invalidation after backoff.
                self.running = false;
                self.requested = false;
                self.started_at = None;
                self.snapshot = None;
                self.completed_at = Some(now);
                self.churn_backoff_at = Some(now);
                return None;
            }
            self.running = false;
            let started = self.started_at.take().filter(|at| {
                now.checked_duration_since(*at).is_some_and(|age| age < READ_WINDOW)
            });
            // Do not make a received-late service value look newly measured.
            // Failed/expired probes keep a completion timestamp for backoff.
            self.snapshot = started.and(value);
            self.completed_at = if self.snapshot.is_some() { started } else { Some(now) };
            None
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn cache() -> &'static std::sync::Mutex<Cache> {
        static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
        CACHE.get_or_init(Default::default)
    }

    /// No I/O and never waits on a worker. Request the next bounded read on
    /// the existing observation path; unmeasured or stale data stays unknown.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn cached_snapshot() -> Option<(bool, String)> {
        cached_witness().map(|witness| witness.value)
    }

    /// Diagnostic-only witness retaining internal generation and actual
    /// sampling start time without changing the read-only snapshot projection.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn cached_witness() -> Option<ClockReadbackWitness> {
        cache().try_lock().ok()?.request_witness(
            crate::odin_resume::recovery::global_wake_epoch(),
            Instant::now(),
        )
    }

    fn parse_properties(text: &str) -> Option<(bool, String)> {
        let mut synchronized = None;
        let mut zone = None;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("NTPSynchronized=") {
                if synchronized.is_some() {
                    return None;
                }
                synchronized = Some(match value {
                    "yes" => true,
                    "no" => false,
                    _ => return None,
                });
            } else if let Some(value) = line.strip_prefix("Timezone=") {
                if zone.is_some()
                    || value.len() > 255
                    || value.split('/').any(|part| {
                        part.is_empty()
                            || matches!(part, "." | "..")
                            || !part
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
                    })
                {
                    return None;
                }
                zone = Some(value.to_owned());
            }
        }
        Some((synchronized?, zone?))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn observe(clock_step: bool) {
        use crate::odin_resume::recovery::global_wake_epoch;
        let ticket = cache()
            .lock()
            .ok()
            .and_then(|mut c| c.poll(global_wake_epoch(), clock_step, Instant::now()));
        let Some(mut ticket) = ticket else { return };
        // Query only two local timedate1 properties. No HTTP, RTC, NTP setter,
        // user preference writes, or waiting on the GUI thread.
        if std::thread::Builder::new()
            .name("aurora-clock-readback".into())
            .spawn(move || loop {
                let value = std::process::Command::new("/usr/bin/timeout")
                    .args([
                        "--kill-after=1s",
                        "2s",
                        "/usr/bin/timedatectl",
                        "--no-pager",
                        "show",
                        "--property=NTPSynchronized",
                        "--property=Timezone",
                    ])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_properties(std::str::from_utf8(&o.stdout).ok()?));
                let Ok(mut c) = cache().lock() else { break };
                c.invalidate(global_wake_epoch(), false);
                match c.finish(ticket, value, Instant::now()) {
                    Some(next) => ticket = next,
                    None => {
                        let synchronized = c.snapshot.as_ref().map(|value| value.0);
                        drop(c);
                        tracing::debug!(
                            ?synchronized,
                            has_timezone = synchronized.is_some(),
                            "refreshed read-only clock diagnostics"
                        );
                        break;
                    }
                }
            })
            .is_err()
        {
            if let Ok(mut c) = cache().lock() {
                // No worker exists to consume a newer generation either.
                let current = c.generation;
                let _ = c.finish(current, None, Instant::now());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;

        #[test]
        fn stale_result_cannot_replace_latest_wake_or_clock_step() {
            let now = Instant::now();
            let mut c = Cache::default();
            assert_eq!(c.poll(0, false, now), None);
            let ticket = c.poll(1, false, now).unwrap();
            assert_eq!(c.poll(1, false, now), None);
            assert_eq!(c.poll(1, true, now), None);
            assert_eq!(c.poll(2, false, now), None);
            let next = c.finish(ticket, Some((true, "Old".into())), now).unwrap();
            assert_eq!(c.request_snapshot(2, now), None);
            assert_eq!(c.finish(next, Some((false, "UTC".into())), now), None);
            assert_eq!(c.request_snapshot(2, now), Some((false, "UTC".into())));
            assert!(c.poll(3, false, now).is_some());
            assert_eq!(c.request_snapshot(3, now), None);
        }


        #[test]
        fn m52n_forward_debounce_retires_real_steps_not_later_notification() {
            use super::super::{ClockJumpDetector, ClockJumpEvent};
            use super::super::super::net_diag::{ClockSyncReport, TimedatectlInfo};
            let now = Instant::now();
            let mut cache = Cache::default();
            let mut detector = ClockJumpDetector::with_debounce(60, 5_000);
            // Same production detector/cache decisions, with injected service
            // values and monotonic/wall samples; no system clock or NTP I/O.
            let mut observe = |wall, ms, wake, cache: &mut Cache| {
                let (jump, discontinuity) = detector.observe_sample(wall, ms, wake);
                let at = now + Duration::from_millis(ms);
                (jump, cache.poll(wake, discontinuity, at), at)
            };
            let snapshot = |sync, zone: &str| Some((sync, zone.to_owned()));
            let local_wall = 1_800_000_000u64;
            let (event,ticket,t) = observe(local_wall, 0, 8, &mut cache);
            assert_eq!(event,None);
            let first = ticket.expect("new wake generation");
            assert_eq!(cache.finish(first,snapshot(true,"UTC"),t),None);
            assert!(cache.request_witness(8,t).unwrap().value.0);

            let (event,ticket,t) = observe(local_wall + 101, 1000, 8, &mut cache);
            assert_eq!(event,Some(ClockJumpEvent{jumped_secs:100}));
            let first_step=ticket.expect("first actual step retires old readback");
            assert_eq!(cache.finish(first_step,snapshot(false,"America/St_Johns"),t),None);
            let readback=cache.request_witness(8,t).unwrap();
            assert!(ClockSyncReport::evaluate(Some(&TimedatectlInfo{
                ntp_synchronized:Some(readback.value.0),..Default::default()
            }),None,Some(local_wall+101)).is_waiting_for_ntp());

            // A second actual step coalesces for CM but cannot preserve the
            // pre-step unsynced diagnostic on the resumed service.
            let (event,ticket,t) = observe(local_wall+202, 2000, 8, &mut cache);
            assert_eq!(event,None);
            assert_eq!(cache.request_witness(8,t),None,"second real step must retire stale offline diagnostic immediately");
            let second_step=ticket.expect("second real step needs its own generation");
            assert_ne!(second_step,first_step);
            assert_eq!(cache.finish(second_step,snapshot(true,"Asia/Kolkata"),t),None);
            let valid=cache.request_witness(8,t).unwrap();
            assert!(ClockSyncReport::evaluate(Some(&TimedatectlInfo{
                ntp_synchronized:Some(valid.value.0),..Default::default()
            }),None,Some(local_wall+202)).is_synced());

            let (event,ticket,t) = observe(local_wall+206,6000,8,&mut cache);
            assert_eq!(event,Some(ClockJumpEvent{jumped_secs:100}),"CM debounce remains unchanged");
            assert_eq!(ticket,None,"coalesced notification without a new step cannot force another read");
            assert_eq!(cache.request_witness(8,t),Some(valid),"valid post-step success survives delayed notification");

            let (event,ticket,t) = observe(local_wall+107,7000,8,&mut cache);
            assert_eq!(event,None);
            assert_eq!(cache.request_witness(8,t),None,"actual backward step retires old success");
            assert!(ticket.is_some());
            let back=ticket.unwrap();

            // A new wake while the backward read is in flight retires that
            // old result, then the newest read is accepted without a fake jump.
            let (event,ticket,t) = observe(local_wall+10_107,8000,9,&mut cache);
            assert_eq!((event,ticket),(None,None));
            assert_eq!(cache.request_witness(9,t),None);
            let latest=cache.finish(back,snapshot(false,"UTC"),t).unwrap();
            assert_ne!(latest,back);
            assert_eq!(cache.finish(latest,snapshot(true,"Asia/Kolkata"),t),None);
            assert!(cache.request_witness(9,t).unwrap().value.0);
        }

        #[test]
        fn m57m_new_monotonic_origin_retires_old_clock_witness_without_cm_step() {
            use super::super::ClockJumpDetector;
            let start = Instant::now();
            let mut cache = Cache::default();
            let mut detector = ClockJumpDetector::default();
            let wall = 1_800_000_000;
            let (event, retired) = detector.observe_sample(wall, 10_000, 8);
            assert_eq!((event, retired), (None, false));
            let first = cache.poll(8, retired, start).unwrap();
            cache.finish(first, Some((true, "UTC".into())), start);
            assert!(cache.request_witness(8, start).unwrap().value.0);
            let refresh_at = start + REFRESH_AFTER;
            let (event, retired) = detector.observe_sample(wall + 15, 25_000, 8);
            assert_eq!((event, retired), (None, false));
            let refresh = cache.poll(8, retired, refresh_at).unwrap();

            // A re-established monotonic origin is not evidence for a CM
            // reconnect. But the pre-origin preference read is no longer current.
            let reset_at = refresh_at + Duration::from_secs(1);
            let (event, retired) = detector.observe_sample(wall + 16, 1_000, 8);
            assert_eq!((event, retired), (None, true));
            assert_eq!(cache.poll(8, retired, reset_at), None);
            assert_eq!(cache.request_witness(8, reset_at), None);
            let latest = cache.finish(refresh, Some((true, "UTC".into())), reset_at).unwrap();
            assert_ne!(latest, refresh);
            assert_eq!(cache.request_witness(8, reset_at), None);
            cache.finish(latest, Some((false, "Asia/Kathmandu".into())), reset_at);
            let exact = cache.request_witness(8, reset_at).unwrap();
            assert_eq!(exact.value, (false, "Asia/Kathmandu".into()));
            let later = reset_at + Duration::from_secs(1);
            let (event, retired) = detector.observe_sample(wall + 17, 2_000, 8);
            assert_eq!((event, retired), (None, false));
            assert_eq!(cache.poll(8, retired, later), None);
            assert_eq!(cache.request_witness(8, later), Some(exact));
        }

        #[test]
        fn same_wake_refresh_expires_old_success_and_recovers_half_hour_zone() {
            let boot = Instant::now();
            let mut c = Cache::default();
            assert_eq!(c.request_snapshot(0, boot), None);
            let ticket = c.poll(0, false, boot).unwrap();
            let utc = parse_properties("Timezone=UTC\nNTPSynchronized=yes");
            assert_eq!(c.finish(ticket, utc, boot), None);
            let before_due = boot + REFRESH_AFTER - Duration::from_millis(1);
            assert_eq!(c.request_snapshot(0, before_due), Some((true, "UTC".into())));
            assert_eq!(c.poll(0, false, before_due), None);

            let due = boot + REFRESH_AFTER;
            assert_eq!(c.request_snapshot(0, due), Some((true, "UTC".into())));
            let refresh = c.poll(0, false, due).unwrap();
            assert_eq!(c.poll(0, false, due), None);
            let expired = boot + MAX_AGE;
            assert_eq!(c.request_snapshot(0, expired), None);
            assert_eq!(c.finish(refresh, None, expired), None);
            assert_eq!(c.request_snapshot(0, expired), None);
            assert_eq!(c.poll(0, false, expired), None);

            let retry_at = expired + REFRESH_AFTER;
            assert_eq!(c.request_snapshot(0, retry_at), None);
            let retry = c.poll(0, false, retry_at).unwrap();
            let half_hour = parse_properties("Timezone=America/St_Johns\nNTPSynchronized=no");
            assert_eq!(c.finish(retry, half_hour, retry_at), None);
            assert_eq!(
                c.request_snapshot(0, retry_at),
                Some((false, "America/St_Johns".into()))
            );
        }

        #[test]
        fn slow_service_reply_cannot_backdate_or_refresh_clock_proof() {
            let t = Instant::now();
            let mut c = Cache::default();
            c.request_snapshot(0, t);
            let first = c.poll(0, false, t).unwrap();
            assert_eq!(c.finish(first, Some((true, "UTC".into())), t + READ_WINDOW), None);
            assert_eq!(c.request_snapshot(0, t + READ_WINDOW), None);
            let next_t = t + READ_WINDOW + REFRESH_AFTER;
            let next = c.poll(0, false, next_t).unwrap();
            c.finish(next, Some((true, "Asia/Kathmandu".into())), next_t + std::time::Duration::from_secs(2));
            assert!(c.request_snapshot(0, next_t + MAX_AGE - std::time::Duration::from_millis(1)).is_some());
            assert_eq!(c.request_snapshot(0, next_t + MAX_AGE), None);
        }

        #[test]
        fn witness_distinguishes_same_value_post_step_and_refresh_until_expiry() {
            let t0 = Instant::now();
            let mut c = Cache::default();
            let t1 = t0 + std::time::Duration::from_secs(1);
            let first = c.poll(8, false, t0).unwrap();
            assert_eq!(c.finish(first, Some((true, "Etc/UTC".into())), t0), None);
            let before = c.request_witness(8, t0).unwrap();
            assert_eq!(before.value, (true, "Etc/UTC".into()));
            assert_eq!(before.sampled_at, t0);

            let stepped = c.poll(8, true, t1).unwrap();
            assert_eq!(c.request_witness(8, t1), None);
            assert_eq!(c.finish(stepped, Some((true, "Etc/UTC".into())), t1), None);
            let after = c.request_witness(8, t1).unwrap();
            assert_eq!(after.value, before.value);
            assert_ne!(after.generation, before.generation);
            assert_eq!(after.sampled_at, t1);
            assert!(after.fresh_at(t1 + MAX_AGE - std::time::Duration::from_millis(1)));
            assert!(!after.fresh_at(t1 + MAX_AGE));
            assert_eq!(c.request_witness(8, t1 + MAX_AGE), None);
        }


        #[test]
        fn m55e_unsynced_wake_and_source_churn_limits_worker_followup() {
            use super::super::super::net_diag::{ClockSyncReport, TimedatectlInfo};
            let t = Instant::now();
            let wall = 1_800_000_000;
            let mut c = Cache::default();
            let first = c.poll(1, false, t).unwrap();
            assert_eq!(c.finish(first, Some((false, "UTC".into())), t), None);
            let waiting = c.request_witness(1, t).unwrap();
            assert!(ClockSyncReport::evaluate(Some(&TimedatectlInfo {
                ntp_synchronized: Some(waiting.value.0),
                ..Default::default()
            }), None, Some(wall)).is_waiting_for_ntp());

            // Resume while waiting; a clock correction and newer wake compete
            // with the old read before its worker can return.
            let resume = t + Duration::from_secs(1);
            let old = c.poll(2, false, resume).unwrap();
            assert_eq!(c.request_witness(2, resume), None);
            assert_eq!(c.poll(2, true, resume), None);
            assert_eq!(c.poll(3, false, resume), None);
            let followup = c.finish(old, Some((true, "UTC".into())), resume).unwrap();
            assert_ne!(followup, old);
            assert_eq!(c.request_witness(3, resume), None);

            // A second discontinuity during the follow-up cancels the in-flight
            // generation. A delayed positive reply cannot prove sync or keep
            // a worker issuing local read commands indefinitely.
            let canceled = resume + Duration::from_secs(1);
            assert_eq!(c.poll(4, false, canceled), None);
            assert_eq!(c.finish(followup, Some((true, "Old".into())), canceled), None,
                "at most one immediate coalesced follow-up per worker");
            assert_eq!(c.request_witness(4, canceled), None);
            assert_eq!(c.poll(4, false, canceled), None);

            // Even fresh wake/step churn cannot bypass the existing refresh
            // interval after exhausting that budget; no stale request survives.
            for second in 1..REFRESH_AFTER.as_secs() {
                let now = canceled + Duration::from_secs(second);
                let wake = 4 + second;
                assert_eq!(c.request_witness(wake, now), None);
                assert_eq!(c.poll(wake, true, now), None);
            }
            let retry_at = canceled + REFRESH_AFTER;
            let wake = 3 + REFRESH_AFTER.as_secs();
            assert_eq!(c.poll(wake, false, retry_at), None,
                "no background retry after the retired requests");
            assert_eq!(c.request_witness(wake, retry_at), None);
            let newest = c.poll(wake, false, retry_at).unwrap();
            assert_ne!(newest, followup);
            assert_eq!(c.finish(newest, Some((true, "Asia/Kolkata".into())), retry_at), None);
            let synced = c.request_witness(wake, retry_at).unwrap();
            assert_eq!(synced.value, (true, "Asia/Kolkata".into()));
            assert!(ClockSyncReport::evaluate(Some(&TimedatectlInfo {
                ntp_synchronized: Some(synced.value.0),
                ..Default::default()
            }), None, Some(wall)).is_synced());
            assert_eq!(c.request_witness(4, retry_at), None);
            assert_eq!(c.poll(wake, false, retry_at), None);
        }

        #[test]
        fn m55e_unsynced_disconnect_and_late_read_stays_unknown_until_new_proof() {
            let t = Instant::now();
            let mut c = Cache::default();
            let ticket = c.poll(1, false, t).unwrap();
            assert_eq!(c.finish(ticket, Some((false, "UTC".into())), t), None);
            let due = t + REFRESH_AFTER;
            assert_eq!(c.request_snapshot(1, due), Some((false, "UTC".into())));
            let disconnected = c.poll(1, false, due).unwrap();
            assert_eq!(c.poll(2, false, due), None);
            let followup = c.finish(disconnected, None, due).unwrap();
            let late = due + READ_WINDOW;
            // Even the newest worker cannot publish a service reply measured
            // outside the read window, after the reconnection.
            assert_eq!(c.finish(followup, Some((true, "UTC".into())), late), None);
            assert_eq!(c.request_witness(2, late), None);
            assert_eq!(c.poll(2, false, late), None);
            for second in 1..REFRESH_AFTER.as_secs() {
                let now = late + Duration::from_secs(second);
                assert_eq!(c.request_witness(2, now), None);
                assert_eq!(c.poll(2, false, now), None);
            }
            let next = late + REFRESH_AFTER;
            assert_eq!(c.request_witness(2, next), None);
            let refreshed = c.poll(2, false, next).unwrap();
            assert_eq!(c.finish(refreshed, Some((true, "UTC".into())), next), None);
            assert_eq!(c.request_witness(2, next).unwrap().sampled_at, next);
        }

        #[test]
        fn clock_readback_needs_both_exact_properties() {
            assert_eq!(
                parse_properties("Timezone=Etc/GMT+8\nNTPSynchronized=no"),
                Some((false, "Etc/GMT+8".into()))
            );
            assert_eq!(
                parse_properties("NTPSynchronized=yes\r\nTimezone=Asia/Kolkata\r\n"),
                Some((true, "Asia/Kolkata".into()))
            );
            for invalid in [
                "NTPSynchronized=yes",
                "NTPSynchronized=maybe\nTimezone=UTC",
                "Timezone=UTC\nTimezone=A\nNTPSynchronized=yes",
                "Timezone=../UTC\nNTPSynchronized=yes",
                "Timezone=\nNTPSynchronized=yes",
            ] {
                assert!(parse_properties(invalid).is_none());
            }
        }
    }
}

/// Emitted when wall-clock time steps forward significantly faster than
/// monotonic elapsed time (e.g. `chronyd` stepping +5,155,145s after cold boot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockJumpEvent {
    /// Forward wall-clock step in seconds beyond elapsed monotonic time.
    pub jumped_secs: u64,
}

/// Tracks `(last_wall_utc, last_monotonic_ms)` to detect forward wall-clock
/// steps (`> threshold_secs`, default 60s) relative to monotonic elapsed time,
/// with multi-step jump debouncing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockJumpDetector {
    last_wake_epoch: Option<u64>,
    last_wall_utc: Option<u64>,
    last_monotonic_ms: Option<u64>,
    threshold_secs: u64,
    debounce_ms: u64,
    last_emit_monotonic_ms: Option<u64>,
    pending_coalesced_secs: u64,
}

impl Default for ClockJumpDetector {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_JUMP_THRESHOLD_SECS)
    }
}

impl ClockJumpDetector {
    pub(crate) const fn new(threshold_secs: u64) -> Self {
        Self {
            last_wake_epoch: None,
            last_wall_utc: None,
            last_monotonic_ms: None,
            threshold_secs,
            debounce_ms: DEFAULT_JUMP_DEBOUNCE_MS,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    #[cfg(test)]
    pub(crate) const fn with_debounce(threshold_secs: u64, debounce_ms: u64) -> Self {
        Self {
            last_wake_epoch: None,
            last_wall_utc: None,
            last_monotonic_ms: None,
            threshold_secs,
            debounce_ms,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    #[cfg(test)]
    pub(crate) const fn with_initial(
        wall_utc: u64,
        monotonic_ms: u64,
        threshold_secs: u64,
    ) -> Self {
        Self {
            last_wake_epoch: Some(0),
            last_wall_utc: Some(wall_utc),
            last_monotonic_ms: Some(monotonic_ms),
            threshold_secs,
            debounce_ms: DEFAULT_JUMP_DEBOUNCE_MS,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    #[cfg(test)]
    pub(crate) const fn last_wall_utc(&self) -> Option<u64> {
        self.last_wall_utc
    }

    #[cfg(test)]
    pub(crate) const fn debounce_ms(&self) -> u64 {
        self.debounce_ms
    }

    #[cfg(test)]
    pub(crate) const fn pending_coalesced_jump_secs(&self) -> u64 {
        self.pending_coalesced_secs
    }

    #[cfg(test)]
    pub(crate) const fn last_emit_monotonic_ms(&self) -> Option<u64> {
        self.last_emit_monotonic_ms
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        self.last_wake_epoch = None;
        self.last_wall_utc = None;
        self.last_monotonic_ms = None;
        self.last_emit_monotonic_ms = None;
        self.pending_coalesced_secs = 0;
    }

    #[cfg(test)]
    pub(crate) fn observe(&mut self, wall_utc: u64, monotonic_ms: u64) -> Option<ClockJumpEvent> {
        self.observe_in_wake_epoch(wall_utc, monotonic_ms, 0)
    }

    pub(crate) fn has_wake_epoch(&self, wake_epoch: u64) -> bool {
        self.last_wake_epoch == Some(wake_epoch)
    }

    /// CLOCK_MONOTONIC does not advance during Linux suspend. A sample in a
    /// different wake epoch cannot measure a step relative to the old sample.
    pub(crate) fn observe_in_wake_epoch(
        &mut self, wall_utc: u64, monotonic_ms: u64, wake_epoch: u64,
    ) -> Option<ClockJumpEvent> {
        let (event, readback_discontinuity) = self.observe_sample(wall_utc, monotonic_ms, wake_epoch);
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        wake_readback::observe(readback_discontinuity);
        #[cfg(not(all(not(test), target_os = "linux", target_arch = "aarch64")))]
        let _ = readback_discontinuity;
        event
    }

    // Reconnect notification is debounced, but a read-only time witness must
    // never span an actual step. A later coalesced notification is not a new
    // step and must not retire an already measured post-step witness either.
    fn observe_sample(
        &mut self, wall_utc: u64, monotonic_ms: u64, wake_epoch: u64,
    ) -> (Option<ClockJumpEvent>, bool) {
        if !self.has_wake_epoch(wake_epoch) {
            self.last_wake_epoch = Some(wake_epoch);
            self.last_wall_utc = Some(wall_utc);
            self.last_monotonic_ms = Some(monotonic_ms);
            self.last_emit_monotonic_ms = None;
            self.pending_coalesced_secs = 0;
            // The caller's cache independently invalidates on the wake
            // epoch, not a fabricated clock-step notification.
            return (None, false);
        }
        // A reset of the monotonic origin retires diagnostic receipts just
        // like a wall discontinuity, but must not fabricate a reconnect step.
        let readback_discontinuity = self.last_wall_utc.zip(self.last_monotonic_ms)
            .is_some_and(|(w, m)| monotonic_ms.checked_sub(m).is_none_or(|d| {
                w.saturating_add(d / 1000).abs_diff(wall_utc) > self.threshold_secs
            }));
        let event = self.observe_wall_step(wall_utc, monotonic_ms);
        (event, readback_discontinuity)
    }

    fn observe_wall_step(&mut self, wall_utc: u64, monotonic_ms: u64) -> Option<ClockJumpEvent> {
        let prev = match (self.last_wall_utc, self.last_monotonic_ms) {
            (Some(w), Some(m)) => Some((w, m)),
            _ => None,
        };
        self.last_wall_utc = Some(wall_utc);
        self.last_monotonic_ms = Some(monotonic_ms);

        let (prev_wall_utc, prev_monotonic_ms) = prev?;
        // A new monotonic origin is a fresh observation epoch, not a chronyd step.
        // Discard debounced samples belonging to the old epoch as well.
        let Some(elapsed_ms) = monotonic_ms.checked_sub(prev_monotonic_ms) else {
            self.last_emit_monotonic_ms = None;
            self.pending_coalesced_secs = 0;
            return None;
        };
        let elapsed_mono_secs = elapsed_ms / 1_000;
        let expected_wall_utc = prev_wall_utc.saturating_add(elapsed_mono_secs);
        // RTC/NTP can undo a forward step after thaw. Never replay a staged
        // forward notification from the old wall-clock epoch on the next sample.
        if expected_wall_utc.saturating_sub(wall_utc) > self.threshold_secs {
            self.pending_coalesced_secs = 0;
            self.last_emit_monotonic_ms = None;
            return None;
        }
        let jumped_secs = wall_utc.saturating_sub(expected_wall_utc);

        let in_debounce = self.debounce_ms > 0
            && self
                .last_emit_monotonic_ms
                .is_some_and(|last_emit| monotonic_ms.saturating_sub(last_emit) < self.debounce_ms);

        if jumped_secs > self.threshold_secs {
            if in_debounce {
                self.pending_coalesced_secs =
                    self.pending_coalesced_secs.saturating_add(jumped_secs);
                return None;
            }
            let total = self.pending_coalesced_secs.saturating_add(jumped_secs);
            self.pending_coalesced_secs = 0;
            self.last_emit_monotonic_ms = Some(monotonic_ms);
            Some(ClockJumpEvent { jumped_secs: total })
        } else if self.pending_coalesced_secs > 0 && !in_debounce {
            let total = self.pending_coalesced_secs;
            self.pending_coalesced_secs = 0;
            self.last_emit_monotonic_ms = Some(monotonic_ms);
            Some(ClockJumpEvent { jumped_secs: total })
        } else {
            None
        }
    }
}

/// Configuration for probing trusted plain-HTTP endpoints for their `Date:`
/// response header when TLS is blocked by clock skew.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlainHttpDateProbeConfig {
    pub endpoints: Vec<String>,
    pub timeout: Duration,
}

impl Default for PlainHttpDateProbeConfig {
    fn default() -> Self {
        Self {
            endpoints: TRUSTED_PLAIN_HTTP_DATE_ENDPOINTS
                .iter()
                .map(|url| (*url).to_owned())
                .collect(),
            timeout: MAX_HTTP_PROBE_TIMEOUT,
        }
    }
}

impl PlainHttpDateProbeConfig {
    /// Construct a probe config, filtering out non-`http://` URLs and clamping
    /// the timeout to the strict `[100ms, 3s]` budget.
    #[cfg(test)]
    pub(crate) fn new(endpoints: Vec<String>, timeout: Duration) -> Self {
        let filtered: Vec<String> = endpoints
            .into_iter()
            .map(|u| u.trim().to_owned())
            .filter(|u| u.starts_with("http://") && u.len() > "http://".len())
            .collect();
        let clamped_timeout = timeout.clamp(MIN_HTTP_PROBE_TIMEOUT, MAX_HTTP_PROBE_TIMEOUT);
        Self { endpoints: filtered, timeout: clamped_timeout }
    }

    /// True when at least one `http://` endpoint is configured and timeout is
    /// strictly positive and `<= 3s`.
    pub(crate) fn is_valid(&self) -> bool {
        !self.endpoints.is_empty()
            && self.endpoints.iter().all(|u| u.starts_with("http://") && u.len() > "http://".len())
            && !self.timeout.is_zero()
            && self.timeout <= MAX_HTTP_PROBE_TIMEOUT
    }
}

/// Extract and parse the `Date:` header from raw HTTP response headers into a
/// Unix UTC timestamp (seconds since `1970-01-01T00:00:00Z`).
pub(crate) fn parse_http_response_date_header(raw_http_headers: &str) -> Option<u64> {
    for raw_line in raw_http_headers.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("date")
            && let Some(utc) = parse_rfc2822_date_utc(value.trim())
        {
            return Some(utc);
        }
    }
    None
}

/// Parse an RFC 2822 / IMF-fixdate timestamp string into Unix UTC seconds.
pub(crate) fn parse_rfc2822_date_utc(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    let rest = if let Some((dow, after_comma)) = s.split_once(',') {
        if !is_valid_rfc2822_weekday(dow.trim()) {
            return None;
        }
        after_comma.trim()
    } else {
        s
    };

    let mut parts = rest.split_ascii_whitespace();
    let day_str = parts.next()?;
    let month_str = parts.next()?;
    let year_str = parts.next()?;
    let time_str = parts.next()?;
    let tz_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if day_str.is_empty() || day_str.len() > 2 || !day_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day: u32 = day_str.parse().ok()?;
    let month = parse_rfc2822_month(month_str)?;

    if year_str.len() != 4 || !year_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = year_str.parse().ok()?;
    if !(1970..=9999).contains(&year) {
        return None;
    }

    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }

    let (hour, minute, second) = parse_hms(time_str)?;
    let tz_offset_secs = parse_rfc2822_tz_offset_secs(tz_str)?;

    let days = days_from_civil(year, month, day);
    let local_secs = i128::from(days) * 86_400
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second);
    let utc_secs = local_secs - i128::from(tz_offset_secs);
    if utc_secs < 0 {
        return None;
    }
    u64::try_from(utc_secs).ok()
}

fn is_valid_rfc2822_weekday(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun"
    )
}

fn parse_rfc2822_month(s: &str) -> Option<u32> {
    match s.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_hms(s: &str) -> Option<(u32, u32, u32)> {
    let mut parts = s.split(':');
    let h_str = parts.next()?;
    let m_str = parts.next()?;
    let s_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if h_str.len() != 2
        || m_str.len() != 2
        || s_str.len() != 2
        || !h_str.bytes().all(|b| b.is_ascii_digit())
        || !m_str.bytes().all(|b| b.is_ascii_digit())
        || !s_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = h_str.parse().ok()?;
    let minute: u32 = m_str.parse().ok()?;
    let second: u32 = s_str.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second.min(59)))
}

fn parse_rfc2822_tz_offset_secs(s: &str) -> Option<i64> {
    if s.eq_ignore_ascii_case("gmt")
        || s.eq_ignore_ascii_case("utc")
        || s.eq_ignore_ascii_case("ut")
        || s.eq_ignore_ascii_case("z")
    {
        return Some(0);
    }
    let bytes = s.as_bytes();
    if bytes.len() != 5 {
        return None;
    }
    let sign: i64 = match bytes[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    if !bytes[1..].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hh: i64 = s[1..3].parse().ok()?;
    let mm: i64 = s[3..5].parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    Some(sign * (hh * 3_600 + mm * 60))
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-days inverse: days since `1970-01-01`.
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Shell-free argv command descriptor (executed directly via `Command::new`,
/// never interpolated through `/bin/sh`).
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[cfg(any(test, target_os = "linux"))]
impl ArgvCommand {
    pub(crate) fn new(program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }
}

/// Build the ordered NTP recovery ladder for Linux handhelds (Odin 3 / SteamOS).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_recovery_ladder_commands() -> Vec<ArgvCommand> {
    vec![
        ArgvCommand::new("chronyc", &["burst", "4/4"]),
        ArgvCommand::new("chronyc", &["makestep"]),
        ArgvCommand::new(
            "busctl",
            &[
                "--system",
                "call",
                "org.freedesktop.timedate1",
                "/org/freedesktop/timedate1",
                "org.freedesktop.timedate1",
                "SetNTP",
                "bb",
                "true",
                "false",
            ],
        ),
    ]
}

// ============================================================================
// Persisted Monotonic UTC Anchor (`ClockGuard` / `clock_anchor.json`)
// ============================================================================

/// Persisted UTC timestamp anchor stored in `clock_anchor.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockAnchor {
    pub last_known_good_utc_secs: u64,
}

/// Result of inspecting the host system clock against the persisted anchor,
/// build floor, and optional plain-HTTP `Date` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockDiagnosis {
    ClockBehindAnchor {
        #[cfg(test)]
        system_utc_secs: u64,
        #[cfg(test)]
        anchor_utc_secs: u64,
        #[cfg(test)]
        behind_secs: u64,
    },
    ClockSkewedVsNetwork {
        #[cfg(test)]
        system_utc_secs: u64,
        #[cfg(test)]
        network_utc_secs: u64,
        #[cfg(test)]
        delta_secs: i64,
    },
    ClockBeforeBuildFloor {
        #[cfg(test)]
        system_utc_secs: u64,
        #[cfg(test)]
        floor_utc_secs: u64,
    },
    ClockHealthy,
}

impl ClockDiagnosis {
    /// Returns `true` when no clock anomaly was detected.
    pub const fn is_healthy(&self) -> bool {
        matches!(self, Self::ClockHealthy)
    }

    /// Build a safe, structured recovery plan for this diagnosis.
    pub fn recovery_plan(&self) -> ClockRecoveryPlan {
        if self.is_healthy() {
            ClockRecoveryPlan {
                #[cfg(test)]
                diagnosis: *self,
                message_zh_cn: "系统时间正常。",
                message_en: "System clock is healthy.",
            }
        } else {
            ClockRecoveryPlan {
                #[cfg(test)]
                diagnosis: *self,
                message_zh_cn: CLOCK_RECOVERY_MSG_ZH_CN,
                message_en: CLOCK_RECOVERY_MSG_EN,
            }
        }
    }
}

/// Structured recovery plan returned to the Game Mode UI when clock drift is detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockRecoveryPlan {
    #[cfg(test)]
    pub diagnosis: ClockDiagnosis,
    pub message_zh_cn: &'static str,
    pub message_en: &'static str,
}

impl ClockRecoveryPlan {
    /// Translate the plan when shown, so a language switch also applies to existing plans.
    /// The public message fields retain their original English and zh-CN values.
    pub fn localized_message(&self) -> &'static str {
        i18n::tr(self.message_en)
    }
}

impl std::fmt::Display for ClockRecoveryPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.localized_message())
    }
}

/// Diagnose cold-boot RTC resets and NTP clock drift.
pub fn diagnose_clock(
    system_utc_secs: u64,
    anchor: Option<u64>,
    http_date_utc_secs: Option<u64>,
) -> ClockDiagnosis {
    if let Some(anchor_utc_secs) = anchor
        && system_utc_secs < anchor_utc_secs.saturating_sub(ANCHOR_BACKWARD_TOLERANCE_SECS)
    {
        return ClockDiagnosis::ClockBehindAnchor {
            #[cfg(test)]
            system_utc_secs,
            #[cfg(test)]
            anchor_utc_secs,
            #[cfg(test)]
            behind_secs: anchor_utc_secs.saturating_sub(system_utc_secs),
        };
    }

    if system_utc_secs < BUILD_FLOOR_UTC_SECS {
        return ClockDiagnosis::ClockBeforeBuildFloor {
            #[cfg(test)]
            system_utc_secs,
            #[cfg(test)]
            floor_utc_secs: BUILD_FLOOR_UTC_SECS,
        };
    }

    if let Some(network_utc_secs) = http_date_utc_secs
        && system_utc_secs.abs_diff(network_utc_secs) > NETWORK_SKEW_TOLERANCE_SECS
    {
        #[cfg(test)]
        let delta_secs = {
            let diff = i128::from(system_utc_secs) - i128::from(network_utc_secs);
            diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
        };
        return ClockDiagnosis::ClockSkewedVsNetwork {
            #[cfg(test)]
            system_utc_secs,
            #[cfg(test)]
            network_utc_secs,
            #[cfg(test)]
            delta_secs,
        };
    }

    ClockDiagnosis::ClockHealthy
}

/// Manages Aurora's persisted `clock_anchor.json` and diagnoses cold-boot RTC resets.
#[derive(Clone, Debug)]
pub struct ClockGuard {
    anchor_path: PathBuf,
    last_known_good_utc_secs: Option<u64>,
}

impl ClockGuard {
    /// On Linux this resolves to $XDG_STATE_HOME/aurora-odin/clock_anchor.json
    /// (normally ~/.local/state/aurora-odin/clock_anchor.json).
    pub fn default_anchor_path() -> Option<PathBuf> {
        Self::state_anchor_path("aurora-odin")
    }

    fn state_anchor_path(application: &str) -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("com", "aurora", application)?;
        Some(dirs.state_dir().unwrap_or_else(|| dirs.data_local_dir()).join(CLOCK_ANCHOR_FILENAME))
    }

    pub fn new(anchor_path: PathBuf) -> Self {
        // Explicit paths (including test workspaces) never consult the real account's anchor.
        let legacy = (Some(anchor_path.as_path()) == Self::default_anchor_path().as_deref())
            .then(|| Self::state_anchor_path("aurora")).flatten();
        Self::with_legacy(anchor_path, legacy.as_deref())
    }

    fn with_legacy(anchor_path: PathBuf, legacy: Option<&Path>) -> Self {
        let value = Self::load_anchor(&anchor_path).or_else(|| {
            let old = Self::load_anchor(legacy?)?;
            // Never remove the old file; fallback also works if migration is read-only.
            let migration = match fs::symlink_metadata(&anchor_path) {
                Ok(_) => Ok(()), // Never replace an existing (even invalid) canonical entry.
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    Self::save_anchor_atomic(&anchor_path, old.last_known_good_utc_secs)
                }
                Err(err) => Err(err),
            };
            if let Err(err) = migration {
                tracing::warn!(kind = ?err.kind(), "failed to persist clock recovery anchor");
            }
            Some(old)
        });
        Self { anchor_path, last_known_good_utc_secs: value.map(|v| v.last_known_good_utc_secs) }
    }

    /// Return the currently loaded anchor timestamp, if any.
    pub const fn anchor_utc_secs(&self) -> Option<u64> {
        self.last_known_good_utc_secs
    }

    /// Load and parse a `clock_anchor.json` file, returning `None` if missing or invalid.
    pub fn load_anchor(path: &Path) -> Option<ClockAnchor> {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > 4096 { return None; }
        let raw = fs::read_to_string(path).ok()?;
        let anchor: ClockAnchor = serde_json::from_str(&raw).ok()?;
        (BUILD_FLOOR_UTC_SECS..=MAX_SANE_ANCHOR_UTC_SECS)
            .contains(&anchor.last_known_good_utc_secs)
            .then_some(anchor)
    }

    /// Atomically write `clock_anchor.json` (write to sibling temp file, `sync_all`, rename).
    pub fn save_anchor_atomic(path: &Path, utc_secs: u64) -> io::Result<()> {
        if !(BUILD_FLOOR_UTC_SECS..=MAX_SANE_ANCHOR_UTC_SECS).contains(&utc_secs) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "anchor outside sane range"));
        }
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut tmp, &ClockAnchor { last_known_good_utc_secs: utc_secs })
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        // Atomic replacement also on Windows: never unlink the previous good
        // anchor before the replacement is ready. Failed temp files are owned.
        tmp.persist(path).map_err(|error| error.error)?;

        Ok(())
    }

    /// Advance and persist the anchor if `utc_secs` is within
    /// `[BUILD_FLOOR_UTC_SECS, MAX_SANE_ANCHOR_UTC_SECS]` and strictly newer
    /// than the stored anchor. Returns `Ok(true)` if updated.
    pub fn record_known_good(&mut self, utc_secs: u64) -> io::Result<bool> {
        if !(BUILD_FLOOR_UTC_SECS..=MAX_SANE_ANCHOR_UTC_SECS).contains(&utc_secs) {
            return Ok(false);
        }
        if self
            .last_known_good_utc_secs
            .is_some_and(|prev| utc_secs <= prev)
        {
            return Ok(false);
        }
        Self::save_anchor_atomic(&self.anchor_path, utc_secs)?;
        self.last_known_good_utc_secs = Some(utc_secs);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT_8_LOCAL_UTC: u64 = SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC + 8;
    const ANCHOR_2026_12_16_UTC: u64 = 1_797_379_200;
    const CHRONYD_STEP_SECS: u64 = 5_155_145;
    const REAL_2026_12_16_155913_UTC: u64 = BOOT_8_LOCAL_UTC + CHRONYD_STEP_SECS;

    #[test]
    fn detects_odin3_boot8_cold_boot_epoch_against_dec16_anchor() {
        let status = detect_cold_boot_epoch(
            BOOT_8_LOCAL_UTC,
            ANCHOR_2026_12_16_UTC,
            DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
        );
        assert_eq!(
            status,
            ClockRecoveryStatus::ColdBootEpochDetected {
                local_utc: BOOT_8_LOCAL_UTC,
                anchor_utc: ANCHOR_2026_12_16_UTC,
            }
        );
        assert!(status.needs_recovery());
        assert!(!status.is_synced());

        assert_eq!(
            detect_cold_boot_epoch(
                REAL_2026_12_16_155913_UTC,
                ANCHOR_2026_12_16_UTC,
                DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
            ),
            ClockRecoveryStatus::Synced
        );
        assert_eq!(
            detect_cold_boot_epoch(
                ANCHOR_2026_12_16_UTC - 60,
                ANCHOR_2026_12_16_UTC,
                DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
            ),
            ClockRecoveryStatus::Synced
        );
    }

    #[test]
    fn w53_clock_sync_evidence_requires_same_epoch_and_real_time_confirmation() {
        use ClockSyncFailure as Failure;
        use ClockSyncSuccess as Success;
        let anchor = BUILD_FLOOR_UTC_SECS + 100_000;
        let before = anchor + 500;
        let steady = ClockSyncEvidence {
            end_wake_epoch: 8, before_utc: before, after_utc: before + 1_800,
            elapsed_secs: 1_800, http_utc: None, ntp_command_ok: true,
        };
        let classify = |evidence| classify_clock_sync(8, 8, anchor, Ok(evidence));
        assert_eq!(classify(steady), Err(Failure::NtpNotConfirmed));
        assert_eq!(classify(ClockSyncEvidence { ntp_command_ok: false, ..steady }), Err(Failure::NoTimeSource));
        assert_eq!(classify(ClockSyncEvidence { end_wake_epoch: 9, ..steady }), Err(Failure::WakeChanged));
        assert_eq!(classify_clock_sync(8, 9, anchor, Ok(steady)), Err(Failure::WakeChanged));
        assert_eq!(classify(ClockSyncEvidence { after_utc: anchor - 1_000, ..steady }), Err(Failure::BelowAnchor));
        assert_eq!(classify_clock_sync(8, 8, 0, Ok(ClockSyncEvidence {
            after_utc: BUILD_FLOOR_UTC_SECS - 1, ..steady
        })), Err(Failure::BelowAnchor));
        assert_eq!(classify(ClockSyncEvidence { after_utc: steady.after_utc + 60, ..steady }), Err(Failure::NtpNotConfirmed));
        assert_eq!(classify(ClockSyncEvidence { after_utc: steady.after_utc + 61, ..steady }), Ok(Success::Stepped(61)));
        assert_eq!(classify(ClockSyncEvidence { after_utc: steady.after_utc - 61, ..steady }), Ok(Success::Stepped(61)));
        assert_eq!(classify(ClockSyncEvidence { http_utc: Some(steady.after_utc + 60), ..steady }), Ok(Success::HttpDateAligned));
        assert_eq!(classify(ClockSyncEvidence { http_utc: Some(steady.after_utc + 61), ..steady }), Err(Failure::HttpDateSkew));
        assert_eq!(measured_clock_step(100, 100 + 1800, 1800), 0);
        assert_eq!(measured_clock_step(1000, 500, 20), 520);
        assert_eq!(classify_clock_sync(8, 8, anchor, Err(Failure::WorkerUnavailable)), Err(Failure::WorkerUnavailable));
    }

    #[test]
    fn m57m_manual_step_without_a_time_source_does_not_confirm_sync() {
        use ClockSyncFailure as Failure;
        use ClockSyncSuccess as Success;
        let anchor = BUILD_FLOOR_UTC_SECS + 100_000;
        let before = anchor + 5_000;
        let attempt = ClockSyncEvidence {
            end_wake_epoch: 9,
            before_utc: before,
            after_utc: before + 1,
            elapsed_secs: 1,
            http_utc: None,
            ntp_command_ok: false,
        };
        for after in [before + 601, before - 599] {
            let manual = ClockSyncEvidence { after_utc: after, ..attempt };
            assert!(measured_clock_step(before, after, 1) > DEFAULT_CLOCK_JUMP_THRESHOLD_SECS);
            assert_eq!(classify_clock_sync(9, 9, anchor, Ok(manual)), Err(Failure::NoTimeSource),
                "a same-wake manual change cannot certify a failed NTP command");
            let proven = ClockSyncEvidence { http_utc: Some(after), ..manual };
            assert_eq!(classify_clock_sync(9, 9, anchor, Ok(proven)), Ok(Success::Stepped(600)));
            assert_eq!(classify_clock_sync(9, 10, anchor, Ok(proven)), Err(Failure::WakeChanged));
            let skewed = ClockSyncEvidence { http_utc: Some(after + 61), ..manual };
            assert_eq!(classify_clock_sync(9, 9, anchor, Ok(skewed)), Err(Failure::HttpDateSkew));
            let genuine = ClockSyncEvidence { ntp_command_ok: true, ..manual };
            assert_eq!(classify_clock_sync(9, 9, anchor, Ok(genuine)), Ok(Success::Stepped(600)));
        }
    }

    #[test]
    fn w53_clock_jump_rebaselines_on_wake_epoch_without_false_step() {
        let mut d = ClockJumpDetector::with_debounce(60, 5_000);
        assert_eq!(d.observe_in_wake_epoch(1_000, 10_000, 8), None);
        assert_eq!(d.observe_in_wake_epoch(1_101, 11_000, 8), Some(ClockJumpEvent { jumped_secs: 100 }));
        assert_eq!(d.observe_in_wake_epoch(1_202, 12_000, 8), None);
        assert_eq!(d.pending_coalesced_jump_secs(), 100);
        assert_eq!(d.last_emit_monotonic_ms(), Some(11_000));
        // 30 minutes of suspended wall time, but only 1s of monotonic time.
        assert_eq!(d.observe_in_wake_epoch(3_003, 13_000, 9), None);
        assert_eq!(d.last_wall_utc(), Some(3_003));
        assert_eq!(d.pending_coalesced_jump_secs(), 0);
        assert_eq!(d.last_emit_monotonic_ms(), None);
        assert_eq!(d.observe_in_wake_epoch(3_009, 19_000, 9), None);
        // A real step after thaw still emits, with no old coalesced amount.
        assert_eq!(d.observe_in_wake_epoch(3_110, 20_000, 9), Some(ClockJumpEvent { jumped_secs: 100 }));
        assert_eq!(d.observe_in_wake_epoch(2_000, 20_100, 10), None);
        assert_eq!(d.observe_in_wake_epoch(2_001, 21_100, 10), None);
        assert_eq!(d.pending_coalesced_jump_secs(), 0);
        assert_eq!(d.last_emit_monotonic_ms(), None);
    }

    #[test]
    fn long_suspend_rejects_stale_success_then_accepts_fresh_same_wake_retry() {
        use ClockSyncFailure as Failure;
        use ClockSyncSuccess as Success;

        let anchor = BUILD_FLOOR_UTC_SECS + 100_000;
        let before_suspend = anchor + 120;
        let suspended_utc = before_suspend + 12 * 60 * 60;
        let mut detector = ClockJumpDetector::default();
        assert_eq!(detector.observe_in_wake_epoch(before_suspend, 10_000, 8), None);
        assert_eq!(detector.observe_in_wake_epoch(suspended_utc, 11_000, 9), None);

        let aligned = ClockSyncEvidence {
            end_wake_epoch: 8,
            before_utc: suspended_utc - 1,
            after_utc: suspended_utc,
            elapsed_secs: 1,
            http_utc: Some(suspended_utc),
            ntp_command_ok: true,
        };
        assert_eq!(
            classify_clock_sync(8, 9, anchor, Ok(aligned)),
            Err(Failure::WakeChanged)
        );
        assert_eq!(
            classify_clock_sync(9, 9, anchor, Ok(aligned)),
            Err(Failure::WakeChanged)
        );

        // A real jump back below the anchor after resume is not success.
        let rolled_back = anchor - 121;
        assert_eq!(detector.observe_in_wake_epoch(rolled_back, 12_000, 9), None);
        assert!(
            detect_cold_boot_epoch(rolled_back, anchor, DEFAULT_CLOCK_SKEW_THRESHOLD_SECS)
                .needs_recovery()
        );
        let failed = ClockSyncEvidence {
            end_wake_epoch: 9,
            before_utc: suspended_utc,
            after_utc: rolled_back,
            http_utc: None,
            ..aligned
        };
        assert_eq!(
            classify_clock_sync(9, 9, anchor, Ok(failed)),
            Err(Failure::BelowAnchor)
        );
        let recovered = ClockSyncEvidence { end_wake_epoch: 9, ..aligned };
        assert_eq!(
            classify_clock_sync(9, 9, anchor, Ok(recovered)),
            Ok(Success::HttpDateAligned)
        );
    }

    #[test]
    fn repeated_dst_local_hour_does_not_look_like_utc_rollback_or_ntp_failure() {
        use ClockSyncFailure as Failure;
        use ClockSyncSuccess as Success;

        // The displayed local time goes backwards; the UTC samples advance.
        let before = parse_rfc2822_date_utc("Sun, 25 Oct 2026 02:59:59 +0200").unwrap();
        let after = parse_rfc2822_date_utc("Sun, 25 Oct 2026 02:00:00 +0100").unwrap();
        assert_eq!(after - before, 1);
        let mut detector = ClockJumpDetector::default();
        assert_eq!(detector.observe_in_wake_epoch(before, 5_000, 5), None);
        assert_eq!(detector.observe_in_wake_epoch(after, 6_000, 5), None);

        let evidence = ClockSyncEvidence {
            end_wake_epoch: 5,
            before_utc: before,
            after_utc: after,
            elapsed_secs: 1,
            http_utc: None,
            ntp_command_ok: true,
        };
        assert_eq!(
            classify_clock_sync(5, 5, before, Ok(evidence)),
            Err(Failure::NtpNotConfirmed)
        );
        let aligned = ClockSyncEvidence { http_utc: Some(after), ..evidence };
        assert_eq!(
            classify_clock_sync(5, 5, before, Ok(aligned)),
            Ok(Success::HttpDateAligned)
        );
    }

    #[test]
    fn rollback_of_monotonic_origin_is_not_a_recovery_receipt() {
        let mut detector = ClockJumpDetector::new(60);
        assert!(detector.observe(1000, 8000).is_none());
        assert!(detector.observe(9000, 70).is_none());
        assert!(detector.observe(9001, 1070).is_none());
    }

    #[test]
    fn invalid_replacement_preserves_last_good_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOCK_ANCHOR_FILENAME);
        ClockGuard::save_anchor_atomic(&path, BUILD_FLOOR_UTC_SECS).unwrap();
        assert!(ClockGuard::save_anchor_atomic(&path, 0).is_err());
        assert_eq!(ClockGuard::load_anchor(&path).unwrap().last_known_good_utc_secs, BUILD_FLOOR_UTC_SECS);
    }

    #[test]
    fn detects_chronyd_5155145s_forward_clock_jump() {
        let mut detector = ClockJumpDetector::default();
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC, 8_000), None);
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC + 10, 18_000), None);

        let jumped_wall = BOOT_8_LOCAL_UTC + 10 + 5 + CHRONYD_STEP_SECS;
        assert_eq!(
            detector.observe(jumped_wall, 23_000),
            Some(ClockJumpEvent { jumped_secs: CHRONYD_STEP_SECS })
        );
        assert_eq!(detector.observe(jumped_wall + 2, 25_000), None);
    }

    #[test]
    fn clock_jump_detector_threshold_and_backward_step() {
        let mut detector = ClockJumpDetector::with_initial(1_000_000, 10_000, 60);
        assert_eq!(detector.observe(1_000_065, 15_000), None);
        assert_eq!(
            detector.observe(1_000_131, 20_000),
            Some(ClockJumpEvent { jumped_secs: 61 })
        );
        assert_eq!(detector.observe(1_000_000, 25_000), None);
    }

    #[test]
    fn post_suspend_wall_rollback_cancels_deferred_forward_event() {
        let mut d = ClockJumpDetector::with_debounce(60, 5_000);
        assert_eq!(d.observe(100, 10), None);
        assert_eq!(d.observe(200, 10), Some(ClockJumpEvent { jumped_secs: 100 }));
        assert_eq!(d.observe(300, 20), None);
        assert_eq!(d.pending_coalesced_jump_secs(), 100);
        assert_eq!(d.observe(100, 30), None);
        assert_eq!(d.observe(106, 6_030), None);
        assert_eq!(d.observe(206, 6_030), Some(ClockJumpEvent { jumped_secs: 100 }));
    }

    #[test]
    fn classifies_tls_clock_skew_errors_accurately() {
        let positive_cases = [
            "NotValidYet",
            "NotYetValid",
            "Expired",
            "Expired { time: 1792281608, not_after: 1790000000 }",
            "CERT_NOT_YET_VALID",
            "X509_V_ERR_CERT_NOT_YET_VALID",
            "NET::ERR_CERT_DATE_INVALID",
            "SEC_E_CERT_EXPIRED",
            "certificate is not yet valid",
            "certificate has expired",
            "error sending request for url (https://api.steampowered.com/): invalid peer certificate: NotValidYet",
            "rustls::Error::InvalidCertificate(NotValidYet)",
            "openssl ssl_connect: certificate is not yet valid",
            "reqwest TLS handshake error: Expired",
        ];
        for msg in positive_cases {
            assert!(is_tls_clock_skew_error(msg), "expected TLS clock-skew match for: {msg}");
        }

        let negative_cases = [
            "",
            "   ",
            "connection refused",
            "dns error: failed to lookup address information",
            "timed out waiting for response",
            "steam guard code expired",
            "refresh token expired",
            "HTTP 503 Service Unavailable",
        ];
        for msg in negative_cases {
            assert!(!is_tls_clock_skew_error(msg), "unexpected TLS clock-skew match for: {msg}");
        }
    }

    #[test]
    fn plain_http_probe_config_enforces_trusted_http_and_3s_timeout() {
        let cfg = PlainHttpDateProbeConfig::default();
        assert!(cfg.is_valid());
        assert_eq!(cfg.timeout, Duration::from_secs(3));
        assert_eq!(
            cfg.endpoints,
            vec![
                "http://fedoraproject.org/static/hotspot.txt".to_owned(),
                "http://connectivitycheck.gstatic.com/generate_204".to_owned(),
            ]
        );

        let custom = PlainHttpDateProbeConfig::new(
            vec![
                "https://should-be-filtered.example/".into(),
                "http://connectivitycheck.gstatic.com/generate_204".into(),
            ],
            Duration::from_secs(15),
        );
        assert!(custom.is_valid());
        assert_eq!(custom.timeout, Duration::from_secs(3));
        assert_eq!(custom.endpoints, vec!["http://connectivitycheck.gstatic.com/generate_204"]);
    }

    #[test]
    fn parses_http_response_date_header_rfc2822() {
        let raw_headers = concat!(
            "HTTP/1.1 204 No Content\r\n",
            "Content-Length: 0\r\n",
            "Date: Wed, 16 Dec 2026 15:59:13 GMT\r\n",
            "Server: gstatic\r\n",
            "\r\n",
            "Date: Thu, 01 Jan 1970 00:00:00 GMT\r\n"
        );
        assert_eq!(
            parse_http_response_date_header(raw_headers),
            Some(REAL_2026_12_16_155913_UTC)
        );
        assert_eq!(
            parse_http_response_date_header("date: Sun, 18 Oct 2026 00:00:00 GMT\n"),
            Some(SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC)
        );
        assert_eq!(
            parse_rfc2822_date_utc("Sun, 18 Oct 2026 08:00:00 +0800"),
            Some(SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC)
        );
        assert_eq!(parse_rfc2822_date_utc("Thu, 29 Feb 2024 00:00:00 GMT"), Some(1_709_164_800));
        assert_eq!(parse_rfc2822_date_utc("Sun, 29 Feb 2026 00:00:00 GMT"), None);
        assert_eq!(parse_rfc2822_date_utc("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));

        let body_only = "HTTP/1.1 200 OK\r\n\r\nDate: Wed, 16 Dec 2026 15:59:13 GMT\r\n";
        assert_eq!(parse_http_response_date_header(body_only), None);
        assert_eq!(parse_rfc2822_date_utc("not a date"), None);
        assert_eq!(parse_rfc2822_date_utc("Wed, 32 Dec 2026 15:59:13 GMT"), None);
        assert_eq!(parse_rfc2822_date_utc("Wed, 16 Dec 2026 24:00:00 GMT"), None);
        assert_eq!(parse_rfc2822_date_utc("Wed, 16 Dec 2026 15:59:13 PST"), None);
    }

    #[test]
    fn builds_expected_ntp_recovery_ladder_commands() {
        let cmds = build_recovery_ladder_commands();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0], ArgvCommand::new("chronyc", &["burst", "4/4"]));
        assert_eq!(cmds[1], ArgvCommand::new("chronyc", &["makestep"]));
        assert_eq!(
            cmds[2],
            ArgvCommand::new(
                "busctl",
                &[
                    "--system",
                    "call",
                    "org.freedesktop.timedate1",
                    "/org/freedesktop/timedate1",
                    "org.freedesktop.timedate1",
                    "SetNTP",
                    "bb",
                    "true",
                    "false",
                ],
            )
        );
        assert!(cmds.iter().all(|c| c.program != "sh" && c.program != "bash"));
    }

    #[test]
    fn multi_step_jump_debounce_coalesces_rapid_ntp_steps() {
        let mut detector = ClockJumpDetector::with_debounce(60, 5_000);
        assert_eq!(detector.debounce_ms(), 5_000);
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC, 8_000), None);

        let wall_1 = BOOT_8_LOCAL_UTC + 2 + 3_000_000;
        assert_eq!(
            detector.observe(wall_1, 10_000),
            Some(ClockJumpEvent { jumped_secs: 3_000_000 })
        );
        assert_eq!(detector.last_emit_monotonic_ms(), Some(10_000));

        let wall_2 = wall_1 + 1 + 2_155_000;
        assert_eq!(detector.observe(wall_2, 11_500), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_000);

        let wall_3 = wall_2 + 1 + 145;
        assert_eq!(detector.observe(wall_3, 13_000), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_145);

        let wall_4 = wall_3 + 1;
        assert_eq!(detector.observe(wall_4, 14_000), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_145);

        let wall_5 = wall_4 + 1;
        assert_eq!(
            detector.observe(wall_5, 15_000),
            Some(ClockJumpEvent { jumped_secs: 2_155_145 })
        );
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);
        assert_eq!(detector.last_emit_monotonic_ms(), Some(15_000));

        detector.reset();
        assert_eq!(detector.last_wall_utc(), None);
        assert_eq!(detector.last_emit_monotonic_ms(), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);
    }

    #[test]
    fn recovery_plan_localizes_at_display_time_without_changing_legacy_fields() {
        let healthy = ClockDiagnosis::ClockHealthy.recovery_plan();
        let recovery = diagnose_clock(0, None, None).recovery_plan();
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                assert_eq!(healthy.localized_message(), i18n::t!("System clock is healthy."));
                assert_eq!(recovery.localized_message(), i18n::tr(CLOCK_RECOVERY_MSG_EN));
                assert_eq!(recovery.to_string(), recovery.localized_message());
                if lang != i18n::Lang::English {
                    assert_ne!(recovery.localized_message(), recovery.message_en);
                }
                assert_eq!(healthy.message_en, "System clock is healthy.");
                assert_eq!(healthy.message_zh_cn, "系统时间正常。");
                assert_eq!(recovery.message_en, CLOCK_RECOVERY_MSG_EN);
                assert_eq!(recovery.message_zh_cn, CLOCK_RECOVERY_MSG_ZH_CN);
            });
        }
    }

    #[test]
    fn clock_guard_diagnose_and_atomic_persistence() {
        let anchor = parse_rfc2822_date_utc("Thu, 17 Dec 2026 04:10:00 GMT").unwrap();
        let reset_rtc_utc = 28_800;

        let diag = diagnose_clock(reset_rtc_utc, Some(anchor), None);
        assert_eq!(
            diag,
            ClockDiagnosis::ClockBehindAnchor {
                system_utc_secs: reset_rtc_utc,
                anchor_utc_secs: anchor,
                behind_secs: anchor - reset_rtc_utc,
            }
        );
        assert!(!diag.is_healthy());
        let plan = diag.recovery_plan();
        assert_eq!(plan.diagnosis, diag);
        assert_eq!(plan.message_zh_cn, CLOCK_RECOVERY_MSG_ZH_CN);
        assert_eq!(plan.message_en, CLOCK_RECOVERY_MSG_EN);

        // Before build floor with no anchor.
        let rtc_2020 = parse_rfc2822_date_utc("Wed, 01 Jan 2020 08:00:00 GMT").unwrap();
        assert_eq!(
            diagnose_clock(rtc_2020, None, None),
            ClockDiagnosis::ClockBeforeBuildFloor {
                system_utc_secs: rtc_2020,
                floor_utc_secs: BUILD_FLOOR_UTC_SECS,
            }
        );

        // Skew vs network & healthy tolerances.
        let net = anchor;
        let older_anchor = net - 3_600;
        assert_eq!(diagnose_clock(net + 180, Some(older_anchor), Some(net)), ClockDiagnosis::ClockHealthy);
        assert_eq!(diagnose_clock(older_anchor - 60, Some(older_anchor), None), ClockDiagnosis::ClockHealthy);
        assert_eq!(
            diagnose_clock(net + 181, Some(older_anchor), Some(net)),
            ClockDiagnosis::ClockSkewedVsNetwork {
                system_utc_secs: net + 181,
                network_utc_secs: net,
                delta_secs: 181,
            }
        );

        // Atomic persistence and monotonic advance.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join(CLOCK_ANCHOR_FILENAME);
        let mut guard = ClockGuard::new(path.clone());
        assert_eq!(guard.anchor_utc_secs(), None);
        assert!(!guard.record_known_good(28_800).unwrap());
        assert!(!path.exists());

        let t1 = 1_797_480_600;
        assert!(guard.record_known_good(t1).unwrap());
        assert_eq!(guard.anchor_utc_secs(), Some(t1));
        assert!(!guard.record_known_good(t1 - 120).unwrap());

        let t2 = t1 + 600;
        assert!(guard.record_known_good(t2).unwrap());
        let reloaded = ClockGuard::new(path);
        assert_eq!(reloaded.anchor_utc_secs(), Some(t2));
    }
}

#[cfg(test)]
mod anchor_migration_tests {
    use super::*;
    #[test]
    fn unwritable_migration_warns_without_paths_and_keeps_the_legacy_anchor() {
        // A regular file as parent fails on Windows and Unix, even with elevated permissions.
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("fixture-legacy.json");
        let blocker = dir.path().join("private-fixture-parent");
        let canonical = blocker.join(CLOCK_ANCHOR_FILENAME);
        let stamp = BUILD_FLOOR_UTC_SECS + 1;
        ClockGuard::save_anchor_atomic(&old, stamp).unwrap();
        fs::write(&blocker, b"keep").unwrap();

        let log = dir.path().join("warnings.log");
        let file = fs::File::create(&log).unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time().with_ansi(false).with_target(false)
            .with_writer(std::sync::Mutex::new(file)).finish();
        let guard = tracing::subscriber::with_default(subscriber, || {
            ClockGuard::with_legacy(canonical, Some(&old))
        });
        assert_eq!(guard.anchor_utc_secs(), Some(stamp));
        assert_eq!(ClockGuard::load_anchor(&old).unwrap().last_known_good_utc_secs, stamp);
        assert_eq!(fs::read(&blocker).unwrap(), b"keep");
        let warning = fs::read_to_string(log).unwrap();
        assert_eq!(warning.lines().count(), 1, "{warning}");
        assert!(warning.contains("WARN") && warning.contains("failed to persist clock recovery anchor"));
        assert!(warning.contains("kind="));
        assert!(!warning.contains("private-fixture-parent") && !warning.contains("fixture-legacy.json"));
        assert!(!warning.contains(&*dir.path().to_string_lossy()));
    }

    #[test]
    fn default_location_migrates_a_valid_legacy_anchor_without_overriding_canonical() {
        let dir = std::env::temp_dir().join(format!("aurora-slot07-clock-{}", std::process::id()));
        let old = dir.join("aurora").join(CLOCK_ANCHOR_FILENAME);
        let new = dir.join("aurora-odin").join(CLOCK_ANCHOR_FILENAME);
        ClockGuard::save_anchor_atomic(&old, BUILD_FLOOR_UTC_SECS + 1).unwrap();
        assert_eq!(ClockGuard::with_legacy(new.clone(), Some(&old)).anchor_utc_secs(), Some(BUILD_FLOOR_UTC_SECS + 1));
        assert!(new.is_file() && old.is_file());
        ClockGuard::save_anchor_atomic(&new, BUILD_FLOOR_UTC_SECS + 2).unwrap();
        assert_eq!(ClockGuard::with_legacy(new.clone(), Some(&old)).anchor_utc_secs(), Some(BUILD_FLOOR_UTC_SECS + 2));
        for p in [new, old] { let _ = fs::remove_file(&p); let _ = fs::remove_dir(p.parent().unwrap()); }
        let _ = fs::remove_dir(dir);
    }
}
