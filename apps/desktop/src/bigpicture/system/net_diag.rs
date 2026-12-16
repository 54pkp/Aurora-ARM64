//! Steam Game Mode network transition monitor (S02.09) and cold-boot NTP clock-sync
//! diagnostics.
//!
//! This module is strictly read-only and observational: it never disconnects,
//! toggles, or mutates active Wi-Fi/network interfaces or the system clock.
//!
//! - [`NetTransitionMonitor`] debounces short connectivity blips (2s by default)
//!   across [`NetConnectivity::{Online, Limited, Offline}`] and emits clear
//!   Simplified Chinese / English user-facing notices.
//! - [`ClockSyncReport`] and [`diagnose_connect_failure`] parse `timedatectl show`
//!   and `chronyc tracking` output and check for obviously stale RTC timestamps
//!   before the build year, distinguishing cold-boot NTP sync waits before Steam
//!   TLS handshakes from genuine offline failures (matching the `300253b`
//!   cold-boot TLS auto-retry fix).

#![allow(dead_code)]

use i18n::Lang;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default debounce window for filtering transient network blips.
pub(crate) const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(2);

/// Minimum plausible calendar year for this build (used to spot an uninitialized
/// or battery-less handheld RTC after a cold boot).
pub(crate) const MIN_VALID_YEAR: i32 = 2026;

/// `2026-01-01T00:00:00Z` in Unix epoch seconds (56 years + 14 leap days = 20,454 days).
pub(crate) const MIN_VALID_UNIX_SECS: u64 = 1_767_225_600;

/// High-level network reachability observed by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum NetConnectivity {
    /// Full internet connectivity is available.
    #[default]
    Online,
    /// Local link/Wi-Fi is up, but internet reachability is restricted or gated
    /// behind a captive portal (web authentication).
    Limited,
    /// No active network connectivity.
    Offline,
}

impl NetConnectivity {
    /// Classify connectivity from read-only link/reachability probe booleans.
    pub(crate) const fn from_probe(link_up: bool, internet_reachable: bool, captive_portal: bool) -> Self {
        if !link_up {
            Self::Offline
        } else if captive_portal || !internet_reachable {
            Self::Limited
        } else {
            Self::Online
        }
    }

    /// Parse read-only NetworkManager connectivity strings (e.g. `nmcli networking connectivity`).
    ///
    /// Returns `None` for `"unknown"` or unrecognized values so callers do not
    /// trigger false offline transitions on transient probe ambiguity.
    pub(crate) fn parse_nm_connectivity(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Online),
            "limited" | "portal" => Some(Self::Limited),
            "none" => Some(Self::Offline),
            _ => None,
        }
    }
}

/// Severity hint for presenting a network or clock-sync notice in Game Mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeSeverity {
    Info,
    Warning,
}

/// User-facing connectivity transition notice emitted by [`NetTransitionMonitor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetNoticeKind {
    /// Stable state transitioned to [`NetConnectivity::Offline`].
    Disconnected,
    /// Stable state transitioned to [`NetConnectivity::Limited`] (e.g. captive portal).
    Limited,
    /// Stable state recovered to [`NetConnectivity::Online`].
    Reconnected,
}

impl NetNoticeKind {
    pub(crate) const fn severity(self) -> NoticeSeverity {
        match self {
            Self::Disconnected | Self::Limited => NoticeSeverity::Warning,
            Self::Reconnected => NoticeSeverity::Info,
        }
    }

    /// Localized user-facing copy in Simplified Chinese or English.
    pub(crate) const fn message(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Self::Disconnected, Lang::SimplifiedChinese) => "网络已断开 · 仍可浏览本地游戏库",
            (Self::Disconnected, _) => "Network disconnected · Local library remains available",
            (Self::Limited, Lang::SimplifiedChinese) => "网络受限 · 可能需要网页认证",
            (Self::Limited, _) => "Limited connectivity · Web login may be required",
            (Self::Reconnected, Lang::SimplifiedChinese) => "网络已重新连接",
            (Self::Reconnected, _) => "Network reconnected",
        }
    }

    /// Convenience wrapper using the active UI language (`i18n::language()`).
    pub(crate) fn localized_message(self) -> &'static str {
        self.message(i18n::language())
    }
}

/// Debounced connectivity transition event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NetNotice {
    pub(crate) from: NetConnectivity,
    pub(crate) to: NetConnectivity,
    pub(crate) kind: NetNoticeKind,
}

impl NetNotice {
    pub(crate) const fn from_transition(from: NetConnectivity, to: NetConnectivity) -> Self {
        let kind = match to {
            NetConnectivity::Offline => NetNoticeKind::Disconnected,
            NetConnectivity::Limited => NetNoticeKind::Limited,
            NetConnectivity::Online => NetNoticeKind::Reconnected,
        };
        Self { from, to, kind }
    }

    pub(crate) const fn severity(self) -> NoticeSeverity {
        self.kind.severity()
    }

    pub(crate) const fn message(self, lang: Lang) -> &'static str {
        self.kind.message(lang)
    }

    pub(crate) fn localized_message(self) -> &'static str {
        self.kind.localized_message()
    }
}

/// S02.09 read-only connectivity transition monitor with transient-blip debouncing.
///
/// Tracks the committed (`stable`) connectivity state and requires any new
/// observed state to persist for at least `debounce` before committing and
/// emitting a [`NetNotice`]. Never mutates or disconnects network interfaces.
#[derive(Clone, Debug)]
pub(crate) struct NetTransitionMonitor {
    stable: NetConnectivity,
    pending: Option<(NetConnectivity, Instant)>,
    debounce: Duration,
}

impl Default for NetTransitionMonitor {
    fn default() -> Self {
        Self::new(NetConnectivity::Online)
    }
}

impl NetTransitionMonitor {
    pub(crate) fn new(initial: NetConnectivity) -> Self {
        Self::with_debounce(initial, DEFAULT_DEBOUNCE)
    }

    pub(crate) fn with_debounce(initial: NetConnectivity, debounce: Duration) -> Self {
        Self { stable: initial, pending: None, debounce }
    }

    pub(crate) const fn stable(&self) -> NetConnectivity {
        self.stable
    }

    pub(crate) fn pending(&self) -> Option<NetConnectivity> {
        self.pending.map(|(state, _)| state)
    }

    pub(crate) const fn debounce(&self) -> Duration {
        self.debounce
    }

    /// Feed a newly observed connectivity sample at timestamp `now`.
    ///
    /// Returns `Some(NetNotice)` only once a state change has remained stable
    /// for at least `self.debounce`. Returning to `self.stable` before the
    /// window elapses cancels the pending transition (blip suppressed).
    pub(crate) fn observe(&mut self, sample: NetConnectivity, now: Instant) -> Option<NetNotice> {
        if sample == self.stable {
            self.pending = None;
            return None;
        }

        if self.debounce.is_zero() {
            let from = self.stable;
            self.stable = sample;
            self.pending = None;
            return Some(NetNotice::from_transition(from, sample));
        }

        match self.pending {
            Some((target, since)) if target == sample => {
                if now.saturating_duration_since(since) >= self.debounce {
                    let from = self.stable;
                    self.stable = sample;
                    self.pending = None;
                    Some(NetNotice::from_transition(from, sample))
                } else {
                    None
                }
            }
            _ => {
                self.pending = Some((sample, now));
                None
            }
        }
    }

    /// Advance the debounce timer without a new probe sample (e.g. on a UI tick).
    pub(crate) fn poll(&mut self, now: Instant) -> Option<NetNotice> {
        let (target, since) = self.pending?;
        if now.saturating_duration_since(since) >= self.debounce {
            let from = self.stable;
            self.stable = target;
            self.pending = None;
            Some(NetNotice::from_transition(from, target))
        } else {
            None
        }
    }
}

/// Parsed subset of `timedatectl show` (`key=value` output).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TimedatectlInfo {
    pub(crate) ntp_synchronized: Option<bool>,
    pub(crate) ntp_enabled: Option<bool>,
    /// Calendar year extracted from `TimeUSec` when present (e.g. `1970`, `2026`).
    pub(crate) time_year: Option<i32>,
}

/// Parsed subset of `chronyc tracking` (`Key : Value` output).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChronyTrackingInfo {
    /// True when `Reference ID` is present and not all-zero (`00000000`).
    pub(crate) has_reference: bool,
    pub(crate) stratum: Option<u8>,
    /// True when `Leap status` explicitly reports `Not synchronised` / `Not synchronized`.
    pub(crate) leap_not_synchronized: bool,
    /// True when `Leap status` reports a synchronized state (`Normal`, `Insert second`, `Delete second`).
    pub(crate) leap_synchronized: bool,
    /// Calendar year extracted from `Ref time (UTC)` when present.
    pub(crate) ref_year: Option<i32>,
    /// Absolute `System time` offset in seconds when parseable.
    pub(crate) system_time_offset_secs: Option<f64>,
}

impl ChronyTrackingInfo {
    /// Whether `chronyc tracking` indicates the system clock is synchronized to NTP.
    pub(crate) fn is_synchronized(&self) -> Option<bool> {
        if self.leap_not_synchronized {
            return Some(false);
        }
        if let Some(stratum) = self.stratum
            && (stratum == 0 || stratum >= 16)
        {
            return Some(false);
        }
        if self.leap_synchronized && self.has_reference && self.stratum.is_some_and(|s| (1..16).contains(&s)) {
            return Some(true);
        }
        if self.stratum.is_some() || self.leap_synchronized || self.has_reference {
            return Some(false);
        }
        None
    }
}

/// High-level clock synchronization state used for cold-boot Steam TLS diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockSyncState {
    /// NTP reports synchronized and the wall clock is at or past the build year.
    Synced,
    /// Clock is waiting for NTP sync or still holds a stale pre-build-year RTC timestamp.
    WaitingForNtp { stale_rtc: bool, ntp_enabled: Option<bool> },
    /// Neither `timedatectl` nor `chronyc` provided a definitive sync signal and
    /// the wall clock looks plausible.
    Unknown,
}

/// Combined cold-boot clock diagnostic report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockSyncReport {
    pub(crate) state: ClockSyncState,
    pub(crate) stale_rtc: bool,
}

impl ClockSyncReport {
    pub(crate) const fn is_waiting_for_ntp(self) -> bool {
        matches!(self.state, ClockSyncState::WaitingForNtp { .. })
    }

    pub(crate) const fn is_synced(self) -> bool {
        matches!(self.state, ClockSyncState::Synced)
    }

    /// Build a diagnostic report from optional `timedatectl show`, `chronyc tracking`,
    /// and wall-clock Unix epoch seconds.
    pub(crate) fn evaluate(
        timedatectl: Option<&TimedatectlInfo>,
        chrony: Option<&ChronyTrackingInfo>,
        now_unix_secs: Option<u64>,
    ) -> Self {
        let wall_stale = now_unix_secs.is_some_and(is_stale_rtc_unix_secs);
        let td_year_stale = timedatectl.and_then(|t| t.time_year).is_some_and(is_stale_rtc_year);
        let chrony_year_stale = chrony.and_then(|c| c.ref_year).is_some_and(is_stale_rtc_year);
        let stale_rtc = wall_stale || td_year_stale;

        let ntp_enabled = timedatectl.and_then(|t| t.ntp_enabled);
        let td_synced = timedatectl.and_then(|t| t.ntp_synchronized);
        let chrony_synced = chrony.and_then(ChronyTrackingInfo::is_synchronized);

        if stale_rtc {
            return Self {
                state: ClockSyncState::WaitingForNtp { stale_rtc: true, ntp_enabled },
                stale_rtc: true,
            };
        }

        match (td_synced, chrony_synced) {
            (Some(false), _) | (_, Some(false)) => Self {
                state: ClockSyncState::WaitingForNtp {
                    stale_rtc: chrony_year_stale,
                    ntp_enabled,
                },
                stale_rtc: chrony_year_stale,
            },
            (Some(true), _) | (_, Some(true)) => Self {
                state: ClockSyncState::Synced,
                stale_rtc: false,
            },
            (None, None) => {
                if chrony_year_stale {
                    Self {
                        state: ClockSyncState::WaitingForNtp { stale_rtc: true, ntp_enabled },
                        stale_rtc: true,
                    }
                } else {
                    Self { state: ClockSyncState::Unknown, stale_rtc: false }
                }
            }
        }
    }
}

/// Returns true when a Unix timestamp predates [`MIN_VALID_YEAR`], indicating an
/// uninitialized or stale handheld RTC before NTP catches up.
pub(crate) const fn is_stale_rtc_unix_secs(unix_secs: u64) -> bool {
    unix_secs < MIN_VALID_UNIX_SECS
}

/// Returns true when a calendar year predates [`MIN_VALID_YEAR`].
pub(crate) const fn is_stale_rtc_year(year: i32) -> bool {
    year < MIN_VALID_YEAR
}

/// Current wall-clock Unix timestamp in seconds (`None` if before 1970).
pub(crate) fn current_unix_secs() -> Option<u64> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn parse_yes_no(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Extract a 4-digit year (e.g. `1970` or `2026`) from a `timedatectl` or `chronyc` date string.
fn extract_year(text: &str) -> Option<i32> {
    for token in text.split(|c: char| !c.is_ascii_digit()) {
        if token.len() == 4
            && let Ok(year) = token.parse::<i32>()
            && (1900..=2200).contains(&year)
        {
            return Some(year);
        }
    }
    None
}

/// Parse `timedatectl show` output (`Key=Value` lines).
pub(crate) fn parse_timedatectl_show(output: &str) -> TimedatectlInfo {
    let mut info = TimedatectlInfo::default();
    for line in output.lines() {
        let Some((key, val)) = line.trim().split_once('=') else {
            continue;
        };
        match key.trim() {
            "NTPSynchronized" => info.ntp_synchronized = parse_yes_no(val),
            "NTP" => info.ntp_enabled = parse_yes_no(val),
            "TimeUSec" => info.time_year = extract_year(val),
            _ => {}
        }
    }
    info
}

/// Parse `chronyc tracking` output (`Key : Value` lines).
pub(crate) fn parse_chronyc_tracking(output: &str) -> ChronyTrackingInfo {
    let mut info = ChronyTrackingInfo::default();
    for line in output.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "reference id" => {
                let id_token = val.split_whitespace().next().unwrap_or("");
                info.has_reference = !id_token.is_empty() && id_token.chars().any(|c| c != '0');
            }
            "stratum" => {
                info.stratum = val.split_whitespace().next().and_then(|s| s.parse::<u8>().ok());
            }
            "ref time (utc)" => {
                info.ref_year = extract_year(val);
            }
            "system time" => {
                info.system_time_offset_secs = val
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(f64::abs);
            }
            "leap status" => {
                let low = val.to_ascii_lowercase();
                if low.contains("not synchron") {
                    info.leap_not_synchronized = true;
                } else if matches!(low.as_str(), "normal" | "insert second" | "delete second") {
                    info.leap_synchronized = true;
                }
            }
            _ => {}
        }
    }
    info
}

/// Match cold-boot TLS certificate-validity error strings (mirrors `300253b` in
/// `crates/client/src/session.rs`).
pub(crate) fn is_tls_clock_skew_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "certificate verify failed",
        "tls_post_process_server_certificate",
        "certificate is not yet valid",
        "certificate has expired",
        "notyetvalid",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

/// High-level diagnosis for why an initial or ongoing Steam connection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectFailureDiagnosis {
    /// Device is online (or link-up) but waiting for `chronyd`/`systemd-timesyncd`
    /// to sync the system clock before Steam TLS certificates validate.
    WaitingForClockSync,
    /// Link is up, but internet reachability is restricted or behind a captive portal.
    LimitedConnectivity,
    /// Host has no active network connectivity.
    Offline,
    /// Network is online and clock is not waiting for NTP; failure is unrelated
    /// to local connectivity or cold-boot clock skew.
    Other,
}

impl ConnectFailureDiagnosis {
    /// User-facing notice in Simplified Chinese or English (`None` for [`Self::Other`]).
    pub(crate) const fn notice(self, lang: Lang) -> Option<&'static str> {
        match (self, lang) {
            (Self::WaitingForClockSync, Lang::SimplifiedChinese) => {
                Some("正在同步系统时间，完成后将自动连接 Steam...")
            }
            (Self::WaitingForClockSync, _) => {
                Some("Syncing system clock, will connect to Steam automatically...")
            }
            (Self::LimitedConnectivity, _) => Some(NetNoticeKind::Limited.message(lang)),
            (Self::Offline, _) => Some(NetNoticeKind::Disconnected.message(lang)),
            (Self::Other, _) => None,
        }
    }

    pub(crate) fn localized_notice(self) -> Option<&'static str> {
        self.notice(i18n::language())
    }
}

/// Distinguish a cold-boot NTP clock-sync wait from a captive portal or genuine
/// offline failure.
pub(crate) fn diagnose_connect_failure(
    connectivity: NetConnectivity,
    clock: ClockSyncReport,
    error_message: Option<&str>,
) -> ConnectFailureDiagnosis {
    if connectivity == NetConnectivity::Offline {
        return ConnectFailureDiagnosis::Offline;
    }

    let tls_skew = error_message.is_some_and(is_tls_clock_skew_error);
    if clock.is_waiting_for_ntp() || (tls_skew && !clock.is_synced()) {
        return ConnectFailureDiagnosis::WaitingForClockSync;
    }

    if connectivity == NetConnectivity::Limited {
        return ConnectFailureDiagnosis::LimitedConnectivity;
    }

    ConnectFailureDiagnosis::Other
}

/// Read-only Linux probe for `timedatectl show` and `chronyc tracking`.
/// Never modifies system clock, NTP services, or network interfaces.
#[cfg(target_os = "linux")]
pub(crate) fn probe_clock_sync() -> ClockSyncReport {
    let td = run_readonly_cmd("timedatectl", &["show", "--property=NTPSynchronized", "--property=NTP", "--property=TimeUSec"])
        .map(|out| parse_timedatectl_show(&out));
    let chrony = run_readonly_cmd("chronyc", &["tracking"]).map(|out| parse_chronyc_tracking(&out));
    ClockSyncReport::evaluate(td.as_ref(), chrony.as_ref(), current_unix_secs())
}

#[cfg(target_os = "linux")]
fn run_readonly_cmd(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_suppresses_transient_offline_blip_and_commits_sustained_drop() {
        let t0 = Instant::now();
        let mut mon = NetTransitionMonitor::new(NetConnectivity::Online);
        assert_eq!(mon.stable(), NetConnectivity::Online);
        assert_eq!(mon.pending(), None);

        // Short 1.5s blip to Offline, then back to Online -> no notice emitted.
        assert_eq!(mon.observe(NetConnectivity::Offline, t0), None);
        assert_eq!(mon.pending(), Some(NetConnectivity::Offline));
        assert_eq!(mon.observe(NetConnectivity::Offline, t0 + Duration::from_millis(1500)), None);
        assert_eq!(mon.observe(NetConnectivity::Online, t0 + Duration::from_millis(1800)), None);
        assert_eq!(mon.stable(), NetConnectivity::Online);
        assert_eq!(mon.pending(), None);

        // Sustained 2.0s drop to Offline -> emits Disconnected notice.
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(mon.observe(NetConnectivity::Offline, t1), None);
        assert_eq!(mon.observe(NetConnectivity::Offline, t1 + Duration::from_millis(1999)), None);
        let notice = mon
            .observe(NetConnectivity::Offline, t1 + Duration::from_secs(2))
            .expect("sustained drop should emit notice");
        assert_eq!(notice.from, NetConnectivity::Online);
        assert_eq!(notice.to, NetConnectivity::Offline);
        assert_eq!(notice.kind, NetNoticeKind::Disconnected);
        assert_eq!(notice.severity(), NoticeSeverity::Warning);
        assert_eq!(notice.message(Lang::SimplifiedChinese), "网络已断开 · 仍可浏览本地游戏库");
        assert_eq!(
            notice.message(Lang::English),
            "Network disconnected · Local library remains available"
        );
        assert_eq!(mon.stable(), NetConnectivity::Offline);
        assert_eq!(mon.pending(), None);

        // Repeated Offline samples do not re-emit.
        assert_eq!(mon.observe(NetConnectivity::Offline, t1 + Duration::from_secs(10)), None);
    }

    #[test]
    fn reconnect_and_captive_portal_limited_transitions_and_poll() {
        let t0 = Instant::now();
        let mut mon = NetTransitionMonitor::new(NetConnectivity::Online);

        // Transition Online -> Limited (captive portal).
        assert_eq!(mon.observe(NetConnectivity::Limited, t0), None);
        let limited = mon
            .poll(t0 + DEFAULT_DEBOUNCE)
            .expect("poll after debounce should commit Limited");
        assert_eq!(limited.from, NetConnectivity::Online);
        assert_eq!(limited.to, NetConnectivity::Limited);
        assert_eq!(limited.kind, NetNoticeKind::Limited);
        assert_eq!(limited.severity(), NoticeSeverity::Warning);
        assert_eq!(limited.message(Lang::SimplifiedChinese), "网络受限 · 可能需要网页认证");
        assert_eq!(limited.message(Lang::English), "Limited connectivity · Web login may be required");

        // Recover Limited -> Online.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(mon.observe(NetConnectivity::Online, t1), None);
        let reconnected = mon
            .observe(NetConnectivity::Online, t1 + DEFAULT_DEBOUNCE)
            .expect("sustained Online should emit Reconnected");
        assert_eq!(reconnected.from, NetConnectivity::Limited);
        assert_eq!(reconnected.to, NetConnectivity::Online);
        assert_eq!(reconnected.kind, NetNoticeKind::Reconnected);
        assert_eq!(reconnected.severity(), NoticeSeverity::Info);
        assert_eq!(reconnected.message(Lang::SimplifiedChinese), "网络已重新连接");
        assert_eq!(reconnected.message(Lang::English), "Network reconnected");
    }

    #[test]
    fn switching_pending_target_restarts_debounce_window() {
        let t0 = Instant::now();
        let mut mon = NetTransitionMonitor::new(NetConnectivity::Online);

        assert_eq!(mon.observe(NetConnectivity::Limited, t0), None);
        // Before 2s elapses, target changes to Offline -> window restarts at t0 + 1.5s.
        assert_eq!(mon.observe(NetConnectivity::Offline, t0 + Duration::from_millis(1500)), None);
        assert_eq!(mon.pending(), Some(NetConnectivity::Offline));
        // At t0 + 2.5s only 1.0s has elapsed for Offline -> still pending.
        assert_eq!(mon.observe(NetConnectivity::Offline, t0 + Duration::from_millis(2500)), None);
        // At t0 + 3.5s -> 2.0s elapsed for Offline -> commits Offline.
        let notice = mon
            .observe(NetConnectivity::Offline, t0 + Duration::from_millis(3500))
            .expect("Offline should commit after its own 2s window");
        assert_eq!(notice.kind, NetNoticeKind::Disconnected);
    }

    #[test]
    fn probe_and_nm_connectivity_classification() {
        assert_eq!(NetConnectivity::from_probe(false, false, false), NetConnectivity::Offline);
        assert_eq!(NetConnectivity::from_probe(false, true, true), NetConnectivity::Offline);
        assert_eq!(NetConnectivity::from_probe(true, false, false), NetConnectivity::Limited);
        assert_eq!(NetConnectivity::from_probe(true, true, true), NetConnectivity::Limited);
        assert_eq!(NetConnectivity::from_probe(true, true, false), NetConnectivity::Online);

        assert_eq!(NetConnectivity::parse_nm_connectivity("full\n"), Some(NetConnectivity::Online));
        assert_eq!(NetConnectivity::parse_nm_connectivity("portal"), Some(NetConnectivity::Limited));
        assert_eq!(NetConnectivity::parse_nm_connectivity("limited"), Some(NetConnectivity::Limited));
        assert_eq!(NetConnectivity::parse_nm_connectivity("none"), Some(NetConnectivity::Offline));
        assert_eq!(NetConnectivity::parse_nm_connectivity("unknown"), None);
        assert_eq!(NetConnectivity::parse_nm_connectivity(""), None);
    }

    #[test]
    fn parse_timedatectl_show_synced_and_unsynced_cold_boot() {
        let unsynced = "\
Timezone=Asia/Shanghai
LocalRTC=no
CanNTP=yes
NTP=yes
NTPSynchronized=no
TimeUSec=Thu 1970-01-01 00:00:14 UTC
";
        let info = parse_timedatectl_show(unsynced);
        assert_eq!(info.ntp_enabled, Some(true));
        assert_eq!(info.ntp_synchronized, Some(false));
        assert_eq!(info.time_year, Some(1970));

        let report = ClockSyncReport::evaluate(Some(&info), None, Some(14));
        assert!(report.is_waiting_for_ntp());
        assert!(report.stale_rtc);
        assert_eq!(
            report.state,
            ClockSyncState::WaitingForNtp { stale_rtc: true, ntp_enabled: Some(true) }
        );

        let synced = "\
NTP=yes
NTPSynchronized=yes
TimeUSec=Wed 2026-12-16 20:24:05 CST
";
        let ok_info = parse_timedatectl_show(synced);
        assert_eq!(ok_info.ntp_synchronized, Some(true));
        assert_eq!(ok_info.time_year, Some(2026));
        let ok_report = ClockSyncReport::evaluate(Some(&ok_info), None, Some(MIN_VALID_UNIX_SECS + 100_000));
        assert!(ok_report.is_synced());
        assert!(!ok_report.stale_rtc);
    }

    #[test]
    fn parse_chronyc_tracking_cold_boot_and_synced() {
        let cold_boot = "\
Reference ID    : 00000000 ()
Stratum         : 0
Ref time (UTC)  : Thu Jan 01 00:00:00 1970
System time     : 0.000000000 seconds fast of NTP time
Last offset     : +0.000000000 seconds
Leap status     : Not synchronised
";
        let cold = parse_chronyc_tracking(cold_boot);
        assert!(!cold.has_reference);
        assert_eq!(cold.stratum, Some(0));
        assert!(cold.leap_not_synchronized);
        assert_eq!(cold.ref_year, Some(1970));
        assert_eq!(cold.is_synchronized(), Some(false));

        let synced = "\
Reference ID    : A29FC801 (time.cloudflare.com)
Stratum         : 4
Ref time (UTC)  : Wed Dec 16 12:24:05 2026
System time     : 0.000123456 seconds fast of NTP time
Last offset     : +0.000012345 seconds
Leap status     : Normal
";
        let ok = parse_chronyc_tracking(synced);
        assert!(ok.has_reference);
        assert_eq!(ok.stratum, Some(4));
        assert!(ok.leap_synchronized);
        assert!(!ok.leap_not_synchronized);
        assert_eq!(ok.ref_year, Some(2026));
        assert_eq!(ok.is_synchronized(), Some(true));
        assert!((ok.system_time_offset_secs.unwrap() - 0.000123456).abs() < 1e-12);
    }

    #[test]
    fn stale_rtc_detection_before_build_year() {
        assert!(is_stale_rtc_unix_secs(0));
        assert!(is_stale_rtc_unix_secs(MIN_VALID_UNIX_SECS - 1));
        assert!(!is_stale_rtc_unix_secs(MIN_VALID_UNIX_SECS));
        assert!(is_stale_rtc_year(1970));
        assert!(is_stale_rtc_year(2025));
        assert!(!is_stale_rtc_year(2026));

        // Even if timedatectl/chronyc are unavailable, an obviously stale wall clock
        // is diagnosed as waiting for NTP sync.
        let report = ClockSyncReport::evaluate(None, None, Some(1_577_836_800)); // 2020-01-01
        assert!(report.is_waiting_for_ntp());
        assert!(report.stale_rtc);
    }

    #[test]
    fn diagnose_distinguishes_cold_boot_clock_sync_from_offline_and_limited() {
        let tls_err = "TLS error: native-tls error: error:0A000086:SSL routines:tls_post_process_server_certificate:certificate verify failed";
        assert!(is_tls_clock_skew_error(tls_err));
        assert!(is_tls_clock_skew_error("certificate is not yet valid"));
        assert!(!is_tls_clock_skew_error("connection refused"));

        let waiting_clock = ClockSyncReport::evaluate(None, None, Some(100));
        let synced_clock = ClockSyncReport { state: ClockSyncState::Synced, stale_rtc: false };
        let unknown_clock = ClockSyncReport { state: ClockSyncState::Unknown, stale_rtc: false };

        // Online + unsynced clock -> WaitingForClockSync with expected zh-CN / EN notices.
        let diag = diagnose_connect_failure(NetConnectivity::Online, waiting_clock, Some(tls_err));
        assert_eq!(diag, ConnectFailureDiagnosis::WaitingForClockSync);
        assert_eq!(
            diag.notice(Lang::SimplifiedChinese),
            Some("正在同步系统时间，完成后将自动连接 Steam...")
        );
        assert_eq!(
            diag.notice(Lang::English),
            Some("Syncing system clock, will connect to Steam automatically...")
        );

        // Online + unknown clock + TLS clock-skew error -> WaitingForClockSync.
        assert_eq!(
            diagnose_connect_failure(NetConnectivity::Online, unknown_clock, Some(tls_err)),
            ConnectFailureDiagnosis::WaitingForClockSync
        );

        // Offline always reports Offline even if clock is unsynced (no network to sync NTP).
        let offline = diagnose_connect_failure(NetConnectivity::Offline, waiting_clock, Some(tls_err));
        assert_eq!(offline, ConnectFailureDiagnosis::Offline);
        assert_eq!(
            offline.notice(Lang::SimplifiedChinese),
            Some("网络已断开 · 仍可浏览本地游戏库")
        );

        // Limited + synced clock -> LimitedConnectivity (captive portal).
        let limited = diagnose_connect_failure(NetConnectivity::Limited, synced_clock, None);
        assert_eq!(limited, ConnectFailureDiagnosis::LimitedConnectivity);
        assert_eq!(
            limited.notice(Lang::SimplifiedChinese),
            Some("网络受限 · 可能需要网页认证")
        );

        // Online + synced clock + non-connectivity error -> Other.
        assert_eq!(
            diagnose_connect_failure(NetConnectivity::Online, synced_clock, Some("steam unavailable")),
            ConnectFailureDiagnosis::Other
        );
        assert_eq!(ConnectFailureDiagnosis::Other.notice(Lang::SimplifiedChinese), None);
    }
}
