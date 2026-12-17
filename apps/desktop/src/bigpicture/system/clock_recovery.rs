//! Cold-boot 08:00 CST clock recovery engine and plain-HTTP `Date` skew probe.
//!
//! On Odin 3 handhelds where `rtc_pm8xxx` is a loadable kernel module, a cold
//! boot after PMIC RTC reset causes `systemd` to advance the system clock to
//! its built-in epoch (`2026-10-18T00:00:00Z` / Oct 18 08:00 CST), ~60 days
//! behind real time. Aurora starts at `t+8s` and immediately hits TLS
//! `CERT_NOT_YET_VALID` failures against Steam and web endpoints.
//!
//! This module provides pure, portable (Linux ARM64 & Windows) detection,
//! plain-HTTP `Date` header parsing (RFC 2822 / IMF-fixdate, zero extra
//! crates), monotonic-vs-wall clock-jump detection to trigger immediate Steam
//! CM reconnect + DNS/HTTP retries, shell-free NTP recovery ladder commands,
//! and localized `zh-CN` / `en` user banners.

#![allow(dead_code)]

use std::time::{Duration, Instant};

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
///
/// When `systemd-timesyncd` and `chronyd` step the clock in multiple rapid
/// stages during cold boot, follow-up jumps within this window are coalesced
/// instead of triggering a Steam CM reconnect storm.
pub(crate) const DEFAULT_JUMP_DEBOUNCE_MS: u64 = 5_000;

/// Strict upper bound on plain-HTTP date probe timeout (3 seconds).
pub(crate) const MAX_HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Strict total wall-time budget across all plain-HTTP fallback endpoints so
/// offline cold boots never stall the UI or background recovery worker.
pub(crate) const MAX_TOTAL_HTTP_PROBE_BUDGET: Duration = Duration::from_secs(5);

/// Minimum allowed plain-HTTP date probe timeout when clamping caller input.
pub(crate) const MIN_HTTP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Trusted non-TLS endpoints whose HTTP `Date:` response header can be probed
/// even when the local clock is months behind and TLS verification fails.
pub(crate) const TRUSTED_PLAIN_HTTP_DATE_ENDPOINTS: [&str; 2] = [
    "http://fedoraproject.org/static/hotspot.txt",
    "http://connectivitycheck.gstatic.com/generate_204",
];

/// Extended multi-region plain-HTTP fallback endpoints (including endpoints
/// reachable from mainland China and global networks) used when TLS fails with
/// `CERT_NOT_YET_VALID`.
pub(crate) const EXTENDED_PLAIN_HTTP_DATE_ENDPOINTS: [&str; 4] = [
    "http://fedoraproject.org/static/hotspot.txt",
    "http://connectivitycheck.gstatic.com/generate_204",
    "http://captive.apple.com/hotspot-detect.html",
    "http://connect.rom.miui.com/generate_204",
];

/// Current state of the cold-boot clock recovery state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClockRecoveryStatus {
    #[default]
    Synced,
    ColdBootEpochDetected {
        local_utc: u64,
        anchor_utc: u64,
    },
    SkewDetectedViaHttpDate {
        local_utc: u64,
        network_utc: u64,
        /// Signed offset `network_utc - local_utc` in seconds (positive when
        /// the local clock is behind network time).
        delta_secs: i64,
    },
    TlsErrorSuspectsClockSkew,
    SyncInProgress,
    RecoveredNeedReconnect {
        jumped_secs: u64,
    },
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

    /// True when the system clock has jumped forward and Steam CM + HTTP/DNS
    /// connections should be recycled immediately.
    pub(crate) const fn needs_reconnect(self) -> bool {
        matches!(self, Self::RecoveredNeedReconnect { .. })
    }
}

/// Compare the local UTC timestamp against a known-good monotonic anchor
/// (e.g. build timestamp or last-known-good persisted UTC timestamp).
pub(crate) fn detect_cold_boot_epoch(
    local_utc: u64,
    anchor_utc: u64,
    tolerance_secs: u64,
) -> ClockRecoveryStatus {
    if local_utc.saturating_add(tolerance_secs) < anchor_utc {
        ClockRecoveryStatus::ColdBootEpochDetected { local_utc, anchor_utc }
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
        ClockRecoveryStatus::SkewDetectedViaHttpDate { local_utc, network_utc, delta_secs }
    } else {
        ClockRecoveryStatus::Synced
    }
}

/// Classify whether a TLS / HTTPS error string indicates a certificate
/// validity-window failure likely caused by system clock skew.
///
/// Matches rustls, OpenSSL/BoringSSL, native-tls/Schannel, and reqwest error
/// messages including `NotValidYet`, `Expired`, `CERT_NOT_YET_VALID`,
/// `certificate is not yet valid`, and `certificate has expired`.
pub(crate) fn is_tls_clock_skew_error(err_msg: &str) -> bool {
    let trimmed = err_msg.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Unambiguous certificate validity-window error markers.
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

    // Bare rustls `CertificateError::Expired` Debug/Display formatting (e.g.
    // `"Expired"` or `"Expired { time: ..., not_after: ... }"`).
    if lower == "expired"
        || lower.starts_with("expired ")
        || lower.starts_with("expired{")
        || lower.starts_with("expired(")
    {
        return true;
    }

    // `"expired"` paired with a TLS / certificate / HTTP-TLS context token so
    // non-TLS messages like `"steam guard code expired"` do not false-positive.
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

/// Emitted when wall-clock time steps forward significantly faster than
/// monotonic elapsed time (e.g. `chronyd` stepping +5,155,145s after cold boot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockJumpEvent {
    /// Forward wall-clock step in seconds beyond elapsed monotonic time.
    pub jumped_secs: u64,
}

/// Tracks `(last_wall_utc, last_monotonic_ms)` to detect forward wall-clock
/// steps (`> threshold_secs`, default 60s) relative to monotonic elapsed time,
/// with multi-step jump debouncing so rapid multi-stage NTP steps coalesce
/// instead of triggering reconnect storms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockJumpDetector {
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
            last_wall_utc: None,
            last_monotonic_ms: None,
            threshold_secs,
            debounce_ms: DEFAULT_JUMP_DEBOUNCE_MS,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    pub(crate) const fn with_debounce(threshold_secs: u64, debounce_ms: u64) -> Self {
        Self {
            last_wall_utc: None,
            last_monotonic_ms: None,
            threshold_secs,
            debounce_ms,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    pub(crate) const fn with_initial(
        wall_utc: u64,
        monotonic_ms: u64,
        threshold_secs: u64,
    ) -> Self {
        Self {
            last_wall_utc: Some(wall_utc),
            last_monotonic_ms: Some(monotonic_ms),
            threshold_secs,
            debounce_ms: DEFAULT_JUMP_DEBOUNCE_MS,
            last_emit_monotonic_ms: None,
            pending_coalesced_secs: 0,
        }
    }

    pub(crate) const fn last_wall_utc(&self) -> Option<u64> {
        self.last_wall_utc
    }

    pub(crate) const fn last_monotonic_ms(&self) -> Option<u64> {
        self.last_monotonic_ms
    }

    pub(crate) const fn threshold_secs(&self) -> u64 {
        self.threshold_secs
    }

    pub(crate) const fn debounce_ms(&self) -> u64 {
        self.debounce_ms
    }

    pub(crate) const fn pending_coalesced_jump_secs(&self) -> u64 {
        self.pending_coalesced_secs
    }

    pub(crate) const fn last_emit_monotonic_ms(&self) -> Option<u64> {
        self.last_emit_monotonic_ms
    }

    pub(crate) fn reset(&mut self) {
        self.last_wall_utc = None;
        self.last_monotonic_ms = None;
        self.last_emit_monotonic_ms = None;
        self.pending_coalesced_secs = 0;
    }

    /// Observe a `(wall_utc, monotonic_ms)` sample.
    ///
    /// Returns `Some(ClockJumpEvent { jumped_secs })` whenever the wall clock
    /// jumped forward by strictly more than `threshold_secs` relative to
    /// elapsed monotonic time since the previous observation. Follow-up jumps
    /// arriving within `debounce_ms` of the previous emission are coalesced
    /// and emitted once the debounce window settles.
    pub(crate) fn observe(&mut self, wall_utc: u64, monotonic_ms: u64) -> Option<ClockJumpEvent> {
        let prev = match (self.last_wall_utc, self.last_monotonic_ms) {
            (Some(w), Some(m)) => Some((w, m)),
            _ => None,
        };
        self.last_wall_utc = Some(wall_utc);
        self.last_monotonic_ms = Some(monotonic_ms);

        let (prev_wall_utc, prev_monotonic_ms) = prev?;
        let elapsed_mono_secs = monotonic_ms.saturating_sub(prev_monotonic_ms) / 1_000;
        let expected_wall_utc = prev_wall_utc.saturating_add(elapsed_mono_secs);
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
    pub(crate) fn new(endpoints: Vec<String>, timeout: Duration) -> Self {
        let filtered: Vec<String> = endpoints
            .into_iter()
            .map(|u| u.trim().to_owned())
            .filter(|u| u.starts_with("http://") && u.len() > "http://".len())
            .collect();
        let clamped_timeout = timeout.clamp(MIN_HTTP_PROBE_TIMEOUT, MAX_HTTP_PROBE_TIMEOUT);
        Self { endpoints: filtered, timeout: clamped_timeout }
    }

    /// Construct a multi-region fallback probe configuration with a tight
    /// per-endpoint timeout (`1.5s`) so all endpoints stay well inside the
    /// strict `5s` total offline budget.
    pub(crate) fn with_extended_fallbacks() -> Self {
        Self::new(
            EXTENDED_PLAIN_HTTP_DATE_ENDPOINTS.iter().map(|url| (*url).to_owned()).collect(),
            Duration::from_millis(1_500),
        )
    }

    /// True when at least one `http://` endpoint is configured and timeout is
    /// strictly positive and `<= 3s`.
    pub(crate) fn is_valid(&self) -> bool {
        !self.endpoints.is_empty()
            && self.endpoints.iter().all(|u| u.starts_with("http://") && u.len() > "http://".len())
            && !self.timeout.is_zero()
            && self.timeout <= MAX_HTTP_PROBE_TIMEOUT
    }

    /// Strict total wall-time budget across all configured endpoints, clamped
    /// to [`MAX_TOTAL_HTTP_PROBE_BUDGET`] (5s) so offline boot never stalls UI.
    pub(crate) fn total_budget(&self) -> Duration {
        let count = u32::try_from(self.endpoints.len()).unwrap_or(u32::MAX);
        self.timeout.saturating_mul(count).min(MAX_TOTAL_HTTP_PROBE_BUDGET)
    }

    /// Compute the bounded timeout for the next endpoint given `remaining`
    /// total budget. Returns `None` once remaining time drops below
    /// [`MIN_HTTP_PROBE_TIMEOUT`].
    pub(crate) fn per_endpoint_budget(&self, remaining: Duration) -> Option<Duration> {
        if remaining < MIN_HTTP_PROBE_TIMEOUT {
            return None;
        }
        Some(self.timeout.min(remaining).min(MAX_HTTP_PROBE_TIMEOUT))
    }

    /// Execute a multi-endpoint plain-HTTP `Date` probe using a caller-supplied
    /// transport closure `fetch(url, bounded_timeout) -> Option<raw_headers>`,
    /// stopping at the first valid `Date:` header or when [`Self::total_budget`]
    /// is exhausted.
    pub(crate) fn probe_http_date_with_runner<F>(&self, mut fetch: F) -> Option<u64>
    where
        F: FnMut(&str, Duration) -> Option<String>,
    {
        if !self.is_valid() {
            return None;
        }
        let budget = self.total_budget();
        let started = Instant::now();
        for endpoint in &self.endpoints {
            let remaining = budget.saturating_sub(started.elapsed());
            let Some(step_timeout) = self.per_endpoint_budget(remaining) else {
                break;
            };
            if let Some(raw_headers) = fetch(endpoint, step_timeout) {
                if let Some(utc) = parse_http_response_date_header(&raw_headers) {
                    return Some(utc);
                }
            }
        }
        None
    }
}

/// Parse the first valid `Date:` header across multiple plain-HTTP responses,
/// allowing callers to fall back seamlessly across endpoints when one fails or
/// returns a malformed/captive-portal header.
pub(crate) fn parse_http_response_date_header_multi(raw_responses: &[&str]) -> Option<u64> {
    for raw in raw_responses {
        if let Some(utc) = parse_http_response_date_header(raw) {
            return Some(utc);
        }
    }
    None
}

/// Extract and parse the `Date:` header from raw HTTP response headers into a
/// Unix UTC timestamp (seconds since `1970-01-01T00:00:00Z`).
///
/// Pure-Rust RFC 2822 / RFC 9110 IMF-fixdate parser with zero external crate
/// dependencies. Stops scanning at the blank line separating headers from body.
pub(crate) fn parse_http_response_date_header(raw_http_headers: &str) -> Option<u64> {
    for raw_line in raw_http_headers.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            // Reached end of HTTP header section; never parse body content.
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

/// Parse an RFC 2822 / IMF-fixdate timestamp string (e.g.
/// `"Wed, 16 Dec 2026 15:59:13 GMT"` or `"Sun, 18 Oct 2026 08:00:00 +0800"`)
/// into Unix UTC seconds.
pub(crate) fn parse_rfc2822_date_utc(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    // Optional day-of-week prefix: `"Sun, "` .. `"Sat, "`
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
    // Clamp RFC 2822 leap second `60` to `59` for POSIX Unix timestamps.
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ArgvCommand {
    pub(crate) fn new(program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }
}

/// Build the ordered NTP recovery ladder for Linux handhelds (Odin 3 / SteamOS):
///
/// 1. `chronyc burst 4/4` — request an immediate burst of NTP measurements.
/// 2. `chronyc makestep` — step the system clock immediately instead of slowly
///    slewing a 60-day offset.
/// 3. `busctl --system call org.freedesktop.timedate1 /org/freedesktop/timedate1
///    org.freedesktop.timedate1 SetNTP bb true false` — ensure `systemd-timedated`
///    NTP synchronization is enabled without interactive polkit prompts.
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

/// Locale selector for clock recovery user banners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BannerLocale {
    En,
    ZhCn,
}

impl BannerLocale {
    pub(crate) const fn from_lang(lang: i18n::Lang) -> Self {
        match lang {
            i18n::Lang::SimplifiedChinese => Self::ZhCn,
            _ => Self::En,
        }
    }

    pub(crate) fn from_code(code: &str) -> Self {
        if code.trim().to_ascii_lowercase().starts_with("zh") {
            Self::ZhCn
        } else {
            Self::En
        }
    }
}

/// User-facing banner text rendered when clock skew or recovery occurs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClockRecoveryBanner {
    pub title: String,
    pub body: String,
    pub action_label: Option<String>,
}

fn format_duration_human(secs: u64, locale: BannerLocale) -> String {
    if secs >= 86_400 {
        let days = secs / 86_400;
        let hours = (secs % 86_400) / 3_600;
        match locale {
            BannerLocale::ZhCn => {
                if hours > 0 {
                    format!("{days} 天 {hours} 小时")
                } else {
                    format!("{days} 天")
                }
            }
            BannerLocale::En => {
                if hours > 0 {
                    format!("{days}d {hours}h")
                } else {
                    format!("{days}d")
                }
            }
        }
    } else if secs >= 3_600 {
        let hours = secs / 3_600;
        let mins = (secs % 3_600) / 60;
        match locale {
            BannerLocale::ZhCn => format!("{hours} 小时 {mins} 分钟"),
            BannerLocale::En => format!("{hours}h {mins}m"),
        }
    } else if secs >= 60 {
        let mins = secs / 60;
        match locale {
            BannerLocale::ZhCn => format!("{mins} 分钟"),
            BannerLocale::En => format!("{mins}m"),
        }
    } else {
        match locale {
            BannerLocale::ZhCn => format!("{secs} 秒"),
            BannerLocale::En => format!("{secs}s"),
        }
    }
}

/// Build a localized `zh-CN` or `en` user banner for `status`.
/// Returns `None` when `status` is [`ClockRecoveryStatus::Synced`].
pub(crate) fn localized_banner(
    status: ClockRecoveryStatus,
    locale: BannerLocale,
) -> Option<ClockRecoveryBanner> {
    match status {
        ClockRecoveryStatus::Synced => None,
        ClockRecoveryStatus::ColdBootEpochDetected { local_utc, anchor_utc } => {
            let behind = format_duration_human(anchor_utc.saturating_sub(local_utc), locale);
            Some(match locale {
                BannerLocale::ZhCn => ClockRecoveryBanner {
                    title: "检测到系统时钟重置（冷启动）".into(),
                    body: format!(
                        "当前系统时间落后约 {behind}，可能导致 HTTPS 证书校验与 Steam 登录失败。正在准备同步网络时间。"
                    ),
                    action_label: Some("立即同步时间".into()),
                },
                BannerLocale::En => ClockRecoveryBanner {
                    title: "Cold-Boot System Clock Reset Detected".into(),
                    body: format!(
                        "System clock is behind by ~{behind}, which can block TLS certificates and Steam sign-in. Ready to sync network time."
                    ),
                    action_label: Some("Sync Time Now".into()),
                },
            })
        }
        ClockRecoveryStatus::SkewDetectedViaHttpDate { delta_secs, .. } => {
            let span = format_duration_human(delta_secs.unsigned_abs(), locale);
            Some(match locale {
                BannerLocale::ZhCn => {
                    let dir = if delta_secs >= 0 { "落后" } else { "超前" };
                    ClockRecoveryBanner {
                        title: "检测到系统时间偏差".into(),
                        body: format!(
                            "网络时间校准显示本机时钟{dir} {span}，建议立即同步以恢复 Steam 与网络服务。"
                        ),
                        action_label: Some("同步网络时间".into()),
                    }
                }
                BannerLocale::En => {
                    let dir = if delta_secs >= 0 { "behind" } else { "ahead of" };
                    ClockRecoveryBanner {
                        title: "System Clock Skew Detected".into(),
                        body: format!(
                            "Network time check shows the local clock is {span} {dir} real time. Sync now to restore Steam and HTTPS connectivity."
                        ),
                        action_label: Some("Sync Network Time".into()),
                    }
                }
            })
        }
        ClockRecoveryStatus::TlsErrorSuspectsClockSkew => Some(match locale {
            BannerLocale::ZhCn => ClockRecoveryBanner {
                title: "安全连接失败：疑似系统时间不准确".into(),
                body: "TLS 证书有效期校验失败，这通常由掌机冷启动后时钟未同步引起。".into(),
                action_label: Some("校准系统时间".into()),
            },
            BannerLocale::En => ClockRecoveryBanner {
                title: "Secure Connection Failed: Possible Clock Skew".into(),
                body: "TLS certificate validity check failed. This is often caused by an unsynced system clock after cold boot.".into(),
                action_label: Some("Sync System Clock".into()),
            },
        }),
        ClockRecoveryStatus::SyncInProgress => Some(match locale {
            BannerLocale::ZhCn => ClockRecoveryBanner {
                title: "正在同步网络时间…".into(),
                body: "正在通过 NTP 校准系统时钟，完成后将自动重新连接 Steam。".into(),
                action_label: None,
            },
            BannerLocale::En => ClockRecoveryBanner {
                title: "Syncing Network Time...".into(),
                body: "Updating the system clock via NTP. Steam will reconnect automatically once synced.".into(),
                action_label: None,
            },
        }),
        ClockRecoveryStatus::RecoveredNeedReconnect { jumped_secs } => {
            let span = format_duration_human(jumped_secs, locale);
            Some(match locale {
                BannerLocale::ZhCn => ClockRecoveryBanner {
                    title: "系统时间已恢复，正在重连 Steam".into(),
                    body: format!(
                        "系统时钟已向前校准 {span}，正在重新建立 Steam 连接并重试网络请求。"
                    ),
                    action_label: Some("立即重连".into()),
                },
                BannerLocale::En => ClockRecoveryBanner {
                    title: "System Clock Restored — Reconnecting".into(),
                    body: format!(
                        "System clock stepped forward by {span}. Reconnecting Steam and retrying network requests."
                    ),
                    action_label: Some("Reconnect Now".into()),
                },
            })
        }
    }
}

/// Stateful coordinator tying cold-boot checks, TLS error signals, HTTP `Date`
/// skew probes, and monotonic-vs-wall clock-jump detection together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClockRecoveryEngine {
    status: ClockRecoveryStatus,
    jump_detector: ClockJumpDetector,
    probe_config: PlainHttpDateProbeConfig,
    skew_threshold_secs: u64,
}

impl Default for ClockRecoveryEngine {
    fn default() -> Self {
        Self {
            status: ClockRecoveryStatus::Synced,
            jump_detector: ClockJumpDetector::default(),
            probe_config: PlainHttpDateProbeConfig::default(),
            skew_threshold_secs: DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
        }
    }
}

impl ClockRecoveryEngine {
    pub(crate) fn status(&self) -> ClockRecoveryStatus {
        self.status
    }

    pub(crate) fn probe_config(&self) -> &PlainHttpDateProbeConfig {
        &self.probe_config
    }

    pub(crate) fn check_cold_boot(&mut self, local_utc: u64, anchor_utc: u64) -> ClockRecoveryStatus {
        let next = detect_cold_boot_epoch(local_utc, anchor_utc, self.skew_threshold_secs);
        if !next.is_synced() {
            self.status = next;
        }
        self.status
    }

    pub(crate) fn on_tls_error(&mut self, err_msg: &str) -> bool {
        if !is_tls_clock_skew_error(err_msg) {
            return false;
        }
        if self.status.is_synced() {
            self.status = ClockRecoveryStatus::TlsErrorSuspectsClockSkew;
        }
        true
    }

    pub(crate) fn on_http_date_headers(
        &mut self,
        local_utc: u64,
        raw_http_headers: &str,
    ) -> Option<ClockRecoveryStatus> {
        let network_utc = parse_http_response_date_header(raw_http_headers)?;
        Some(self.apply_network_utc(local_utc, network_utc))
    }

    /// Evaluate multiple plain-HTTP responses in order, applying the first
    /// valid `Date:` header timestamp.
    pub(crate) fn on_multi_endpoint_http_headers(
        &mut self,
        local_utc: u64,
        raw_responses: &[&str],
    ) -> Option<ClockRecoveryStatus> {
        let network_utc = parse_http_response_date_header_multi(raw_responses)?;
        Some(self.apply_network_utc(local_utc, network_utc))
    }

    /// Handle a TLS error (e.g. `CERT_NOT_YET_VALID`) and immediately run a
    /// strictly bounded multi-endpoint plain-HTTP `Date:` header fallback.
    pub(crate) fn on_tls_error_with_http_fallback<F>(
        &mut self,
        local_utc: u64,
        err_msg: &str,
        fetch: F,
    ) -> ClockRecoveryStatus
    where
        F: FnMut(&str, Duration) -> Option<String>,
    {
        if !self.on_tls_error(err_msg) {
            return self.status;
        }
        if let Some(network_utc) = self.probe_config.probe_http_date_with_runner(fetch) {
            return self.apply_network_utc(local_utc, network_utc);
        }
        self.status
    }

    fn apply_network_utc(&mut self, local_utc: u64, network_utc: u64) -> ClockRecoveryStatus {
        let assessed = assess_http_date_skew(local_utc, network_utc, self.skew_threshold_secs);
        if !assessed.is_synced() {
            self.status = assessed;
        } else if matches!(
            self.status,
            ClockRecoveryStatus::TlsErrorSuspectsClockSkew
                | ClockRecoveryStatus::ColdBootEpochDetected { .. }
                | ClockRecoveryStatus::SkewDetectedViaHttpDate { .. }
        ) {
            self.status = ClockRecoveryStatus::Synced;
        }
        self.status
    }

    pub(crate) fn begin_sync(&mut self) {
        self.status = ClockRecoveryStatus::SyncInProgress;
    }

    /// Sample `(wall_utc, monotonic_ms)`; if a forward wall-clock step is
    /// detected, transition to [`ClockRecoveryStatus::RecoveredNeedReconnect`]
    /// and return the [`ClockJumpEvent`].
    pub(crate) fn observe_clock(
        &mut self,
        wall_utc: u64,
        monotonic_ms: u64,
    ) -> Option<ClockJumpEvent> {
        let event = self.jump_detector.observe(wall_utc, monotonic_ms)?;
        self.status =
            ClockRecoveryStatus::RecoveredNeedReconnect { jumped_secs: event.jumped_secs };
        Some(event)
    }

    /// Clear `RecoveredNeedReconnect` once Steam CM reconnect + HTTP retry have
    /// been triggered.
    pub(crate) fn acknowledge_reconnect(&mut self) {
        if self.status.needs_reconnect() {
            self.status = ClockRecoveryStatus::Synced;
        }
    }

    pub(crate) fn banner(&self, locale: BannerLocale) -> Option<ClockRecoveryBanner> {
        localized_banner(self.status, locale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real Odin 3 Boot -8/-9 forensic timestamp: `2026-10-18T00:00:08Z`
    /// (`t+8s` after systemd built-in epoch `2026-10-18T00:00:00Z`).
    const BOOT_8_LOCAL_UTC: u64 = SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC + 8; // 1_792_281_608

    /// Real Odin 3 anchor date: `2026-12-16T00:00:00Z`.
    const ANCHOR_2026_12_16_UTC: u64 = 1_797_379_200;

    /// Real `chronyd` step observed in Boot -8/-9: `+5,155,145s`.
    const CHRONYD_STEP_SECS: u64 = 5_155_145;

    /// `BOOT_8_LOCAL_UTC + CHRONYD_STEP_SECS` = `2026-12-16T15:59:13Z`.
    const REAL_2026_12_16_155913_UTC: u64 = BOOT_8_LOCAL_UTC + CHRONYD_STEP_SECS; // 1_797_436_753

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

        // Synced clock at or after anchor.
        assert_eq!(
            detect_cold_boot_epoch(
                REAL_2026_12_16_155913_UTC,
                ANCHOR_2026_12_16_UTC,
                DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
            ),
            ClockRecoveryStatus::Synced
        );

        // Within tolerance (e.g. 60s behind anchor with 120s tolerance).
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
    fn detects_chronyd_5155145s_forward_clock_jump() {
        let mut detector = ClockJumpDetector::default();

        // First sample seeds baseline at Boot -8 t+8s.
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC, 8_000), None);

        // Normal progression: 10s monotonic, 10s wall.
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC + 10, 18_000), None);

        // chronyd steps wall clock forward by +5,155,145s during a 5s tick.
        let jumped_wall = BOOT_8_LOCAL_UTC + 10 + 5 + CHRONYD_STEP_SECS;
        assert_eq!(
            detector.observe(jumped_wall, 23_000),
            Some(ClockJumpEvent { jumped_secs: CHRONYD_STEP_SECS })
        );

        // Subsequent normal tick does not re-trigger.
        assert_eq!(detector.observe(jumped_wall + 2, 25_000), None);
    }

    #[test]
    fn clock_jump_detector_threshold_and_backward_step() {
        let mut detector = ClockJumpDetector::with_initial(1_000_000, 10_000, 60);

        // Exactly 60s forward beyond monotonic elapsed -> not > 60s.
        assert_eq!(detector.observe(1_000_065, 15_000), None);

        // 61s forward beyond monotonic elapsed -> triggers.
        assert_eq!(
            detector.observe(1_000_131, 20_000),
            Some(ClockJumpEvent { jumped_secs: 61 })
        );

        // Backward wall-clock adjustment must not underflow or fire.
        assert_eq!(detector.observe(1_000_000, 25_000), None);
    }

    #[test]
    fn classifies_tls_clock_skew_errors_accurately() {
        let positive_cases = [
            "NotValidYet",
            "Expired",
            "Expired { time: 1792281608, not_after: 1790000000 }",
            "CERT_NOT_YET_VALID",
            "X509_V_ERR_CERT_NOT_YET_VALID",
            "certificate is not yet valid",
            "certificate has expired",
            "error sending request for url (https://api.steampowered.com/): invalid peer certificate: NotValidYet",
            "rustls::Error::InvalidCertificate(NotValidYet)",
            "openssl ssl_connect: certificate is not yet valid",
            "reqwest TLS handshake error: Expired",
        ];
        for msg in positive_cases {
            assert!(
                is_tls_clock_skew_error(msg),
                "expected TLS clock-skew match for: {msg}"
            );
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
            assert!(
                !is_tls_clock_skew_error(msg),
                "unexpected TLS clock-skew match for: {msg}"
            );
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

        // Strips HTTPS endpoints and clamps timeout > 3s down to 3s.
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

        // Built-in systemd epoch in GMT and equivalent Asia/Shanghai +0800.
        assert_eq!(
            parse_http_response_date_header("date: Sun, 18 Oct 2026 00:00:00 GMT\n"),
            Some(SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC)
        );
        assert_eq!(
            parse_rfc2822_date_utc("Sun, 18 Oct 2026 08:00:00 +0800"),
            Some(SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC)
        );

        // Leap day valid in 2024, invalid in 2026.
        assert_eq!(parse_rfc2822_date_utc("Thu, 29 Feb 2024 00:00:00 GMT"), Some(1_709_164_800));
        assert_eq!(parse_rfc2822_date_utc("Sun, 29 Feb 2026 00:00:00 GMT"), None);

        // Unix epoch itself.
        assert_eq!(parse_rfc2822_date_utc("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));

        // Body-only Date header after blank line must be ignored.
        let body_only = "HTTP/1.1 200 OK\r\n\r\nDate: Wed, 16 Dec 2026 15:59:13 GMT\r\n";
        assert_eq!(parse_http_response_date_header(body_only), None);

        // Malformed inputs.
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
    fn localized_banners_cover_all_statuses_in_zh_cn_and_en() {
        assert_eq!(localized_banner(ClockRecoveryStatus::Synced, BannerLocale::En), None);
        assert_eq!(localized_banner(ClockRecoveryStatus::Synced, BannerLocale::ZhCn), None);

        let statuses = [
            ClockRecoveryStatus::ColdBootEpochDetected {
                local_utc: BOOT_8_LOCAL_UTC,
                anchor_utc: ANCHOR_2026_12_16_UTC,
            },
            ClockRecoveryStatus::SkewDetectedViaHttpDate {
                local_utc: BOOT_8_LOCAL_UTC,
                network_utc: REAL_2026_12_16_155913_UTC,
                delta_secs: CHRONYD_STEP_SECS as i64,
            },
            ClockRecoveryStatus::TlsErrorSuspectsClockSkew,
            ClockRecoveryStatus::SyncInProgress,
            ClockRecoveryStatus::RecoveredNeedReconnect { jumped_secs: CHRONYD_STEP_SECS },
        ];

        for status in statuses {
            let en = localized_banner(status, BannerLocale::En)
                .expect("non-synced status must have English banner");
            let zh = localized_banner(status, BannerLocale::ZhCn)
                .expect("non-synced status must have zh-CN banner");
            assert!(!en.title.is_empty() && !en.body.is_empty());
            assert!(!zh.title.is_empty() && !zh.body.is_empty());
            assert_ne!(en.title, zh.title);
        }

        assert_eq!(BannerLocale::from_code("zh-CN"), BannerLocale::ZhCn);
        assert_eq!(BannerLocale::from_code("en-US"), BannerLocale::En);
        assert_eq!(BannerLocale::from_lang(i18n::Lang::SimplifiedChinese), BannerLocale::ZhCn);
        assert_eq!(BannerLocale::from_lang(i18n::Lang::English), BannerLocale::En);
    }

    #[test]
    fn engine_end_to_end_boot8_recovery_lifecycle() {
        let mut engine = ClockRecoveryEngine::default();
        assert!(engine.status().is_synced());

        // 1. Seed monotonic/wall clock at Boot -8 t+8s.
        assert_eq!(engine.observe_clock(BOOT_8_LOCAL_UTC, 8_000), None);

        // 2. Cold-boot anchor check flags Oct 18 vs Dec 16.
        assert_eq!(
            engine.check_cold_boot(BOOT_8_LOCAL_UTC, ANCHOR_2026_12_16_UTC),
            ClockRecoveryStatus::ColdBootEpochDetected {
                local_utc: BOOT_8_LOCAL_UTC,
                anchor_utc: ANCHOR_2026_12_16_UTC,
            }
        );

        // 3. Plain-HTTP Date probe confirms +5,155,145s skew.
        let headers = "HTTP/1.1 204 No Content\r\nDate: Wed, 16 Dec 2026 15:59:13 GMT\r\n\r\n";
        assert_eq!(
            engine.on_http_date_headers(BOOT_8_LOCAL_UTC, headers),
            Some(ClockRecoveryStatus::SkewDetectedViaHttpDate {
                local_utc: BOOT_8_LOCAL_UTC,
                network_utc: REAL_2026_12_16_155913_UTC,
                delta_secs: CHRONYD_STEP_SECS as i64,
            })
        );

        // 4. Recovery ladder runs.
        engine.begin_sync();
        assert_eq!(engine.status(), ClockRecoveryStatus::SyncInProgress);
        assert!(engine.banner(BannerLocale::ZhCn).is_some());

        // 5. chronyd steps clock forward -> RecoveredNeedReconnect.
        let event = engine.observe_clock(REAL_2026_12_16_155913_UTC + 4, 12_000);
        assert_eq!(event, Some(ClockJumpEvent { jumped_secs: CHRONYD_STEP_SECS }));
        assert_eq!(
            engine.status(),
            ClockRecoveryStatus::RecoveredNeedReconnect { jumped_secs: CHRONYD_STEP_SECS }
        );
        assert!(engine.status().needs_reconnect());

        // 6. After Steam CM reconnect + HTTP retry are kicked off, reset to Synced.
        engine.acknowledge_reconnect();
        assert_eq!(engine.status(), ClockRecoveryStatus::Synced);
        assert_eq!(engine.banner(BannerLocale::En), None);
    }

    #[test]
    fn multi_step_jump_debounce_coalesces_rapid_ntp_steps() {
        let mut detector = ClockJumpDetector::with_debounce(60, 5_000);
        assert_eq!(detector.debounce_ms(), 5_000);
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);

        // Seed baseline at Boot -8 t+8s.
        assert_eq!(detector.observe(BOOT_8_LOCAL_UTC, 8_000), None);

        // Step 1 at t=10s: systemd-timesyncd steps +3,000,000s -> emits immediately.
        let wall_1 = BOOT_8_LOCAL_UTC + 2 + 3_000_000;
        assert_eq!(
            detector.observe(wall_1, 10_000),
            Some(ClockJumpEvent { jumped_secs: 3_000_000 })
        );
        assert_eq!(detector.last_emit_monotonic_ms(), Some(10_000));

        // Step 2 at t=11.5s (inside 5s debounce): chronyd coarse step +2,155,000s -> coalesced.
        let wall_2 = wall_1 + 1 + 2_155_000;
        assert_eq!(detector.observe(wall_2, 11_500), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_000);

        // Step 3 at t=13.0s (still inside 5s debounce): fine step +145s -> coalesced.
        let wall_3 = wall_2 + 1 + 145;
        assert_eq!(detector.observe(wall_3, 13_000), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_145);

        // Normal tick at t=14.0s (4s since last emit) -> still debouncing.
        let wall_4 = wall_3 + 1;
        assert_eq!(detector.observe(wall_4, 14_000), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 2_155_145);

        // Normal tick at t=15.0s (5s since last emit) -> emits coalesced multi-step jump.
        let wall_5 = wall_4 + 1;
        assert_eq!(
            detector.observe(wall_5, 15_000),
            Some(ClockJumpEvent { jumped_secs: 2_155_145 })
        );
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);
        assert_eq!(detector.last_emit_monotonic_ms(), Some(15_000));

        // Reset clears all tracked state.
        detector.reset();
        assert_eq!(detector.last_wall_utc(), None);
        assert_eq!(detector.last_emit_monotonic_ms(), None);
        assert_eq!(detector.pending_coalesced_jump_secs(), 0);
    }

    #[test]
    fn tls_cert_not_yet_valid_triggers_multi_endpoint_plain_http_fallback_with_bounded_timeouts() {
        let cfg = PlainHttpDateProbeConfig::with_extended_fallbacks();
        assert!(cfg.is_valid());
        assert_eq!(cfg.endpoints.len(), 4);
        assert_eq!(cfg.timeout, Duration::from_millis(1_500));
        assert_eq!(cfg.total_budget(), MAX_TOTAL_HTTP_PROBE_BUDGET);
        assert_eq!(cfg.per_endpoint_budget(Duration::from_millis(50)), None);
        assert_eq!(
            cfg.per_endpoint_budget(Duration::from_millis(800)),
            Some(Duration::from_millis(800))
        );
        assert_eq!(
            cfg.per_endpoint_budget(Duration::from_secs(10)),
            Some(Duration::from_millis(1_500))
        );

        // Multi-endpoint parser skips malformed / missing Date headers and picks first valid one.
        let bad_resp = "HTTP/1.1 503 Service Unavailable\r\nDate: garbage\r\n\r\n";
        let good_resp = "HTTP/1.1 204 No Content\r\nDate: Wed, 16 Dec 2026 15:59:13 GMT\r\n\r\n";
        assert_eq!(
            parse_http_response_date_header_multi(&["", bad_resp, good_resp]),
            Some(REAL_2026_12_16_155913_UTC)
        );

        // Duplicate malformed Date header before valid Date header in same response.
        let dup_headers =
            "HTTP/1.1 200 OK\r\nDate: not-valid\r\nDate: Wed, 16 Dec 2026 15:59:13 GMT\r\n\r\n";
        assert_eq!(
            parse_http_response_date_header(dup_headers),
            Some(REAL_2026_12_16_155913_UTC)
        );

        // Engine fallback: first endpoint fails (e.g. offline/blocked), second returns valid Date.
        let mut engine = ClockRecoveryEngine::default();
        let mut seen_endpoints: Vec<(String, Duration)> = Vec::new();
        let status = engine.on_tls_error_with_http_fallback(
            BOOT_8_LOCAL_UTC,
            "X509_V_ERR_CERT_NOT_YET_VALID",
            |url, timeout| {
                seen_endpoints.push((url.to_owned(), timeout));
                assert!(timeout >= MIN_HTTP_PROBE_TIMEOUT && timeout <= MAX_HTTP_PROBE_TIMEOUT);
                if seen_endpoints.len() == 1 {
                    None
                } else {
                    Some(good_resp.to_owned())
                }
            },
        );
        assert_eq!(seen_endpoints.len(), 2);
        assert_eq!(
            status,
            ClockRecoveryStatus::SkewDetectedViaHttpDate {
                local_utc: BOOT_8_LOCAL_UTC,
                network_utc: REAL_2026_12_16_155913_UTC,
                delta_secs: CHRONYD_STEP_SECS as i64,
            }
        );

        // Offline boot: all plain-HTTP endpoints fail quickly -> stays TlsErrorSuspectsClockSkew.
        let mut offline_engine = ClockRecoveryEngine::default();
        let offline_status = offline_engine.on_tls_error_with_http_fallback(
            BOOT_8_LOCAL_UTC,
            "ERR_CERT_DATE_INVALID",
            |_url, timeout| {
                assert!(timeout <= MAX_HTTP_PROBE_TIMEOUT);
                None
            },
        );
        assert_eq!(offline_status, ClockRecoveryStatus::TlsErrorSuspectsClockSkew);
    }

    #[test]
    fn extended_tls_clock_skew_markers_recognized() {
        assert!(is_tls_clock_skew_error("NotYetValid"));
        assert!(is_tls_clock_skew_error("NET::ERR_CERT_DATE_INVALID"));
        assert!(is_tls_clock_skew_error("SEC_E_CERT_EXPIRED"));
    }
}
