//! Cold-boot NTP clock-sync diagnostics (`timedatectl show` & `chronyc tracking`).
//!
//! Strictly read-only and observational: never disconnects, toggles, or mutates
//! network interfaces or the system clock.

use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum plausible calendar year for this build (used to spot an uninitialized
/// or battery-less handheld RTC after a cold boot).
pub(crate) const MIN_VALID_YEAR: i32 = 2026;

/// `2026-01-01T00:00:00Z` in Unix epoch seconds (56 years + 14 leap days = 20,454 days).
pub(crate) const MIN_VALID_UNIX_SECS: u64 = 1_767_225_600;

/// Maximum absolute `chronyc tracking` system-time offset (seconds) still
/// considered synchronized; larger offsets mean `chronyd` has not finished
/// stepping a cold-boot clock skew.
pub(crate) const MAX_SYNCED_OFFSET_SECS: f64 = 120.0;

/// Parsed subset of `timedatectl show` (`key=value` output).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TimedatectlInfo {
    pub(crate) ntp_synchronized: Option<bool>,
    #[cfg(test)]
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
        if let Some(offset) = self.system_time_offset_secs
            && (!offset.is_finite() || offset > MAX_SYNCED_OFFSET_SECS)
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
    WaitingForNtp {
        #[cfg(test)]
        stale_rtc: bool,
        #[cfg(test)]
        ntp_enabled: Option<bool>,
    },
    /// Neither `timedatectl` nor `chronyc` provided a definitive sync signal and
    /// the wall clock looks plausible.
    Unknown,
}

/// Combined cold-boot clock diagnostic report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockSyncReport {
    pub(crate) state: ClockSyncState,
    #[cfg(test)]
    pub(crate) stale_rtc: bool,
}

impl ClockSyncReport {
    pub(crate) const fn is_waiting_for_ntp(self) -> bool {
        matches!(self.state, ClockSyncState::WaitingForNtp { .. })
    }

    #[cfg(test)]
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

        #[cfg(test)]
        let ntp_enabled = timedatectl.and_then(|t| t.ntp_enabled);
        let td_synced = timedatectl.and_then(|t| t.ntp_synchronized);
        let chrony_synced = chrony.and_then(ChronyTrackingInfo::is_synchronized);

        if stale_rtc {
            return Self {
                state: ClockSyncState::WaitingForNtp {
                    #[cfg(test)]
                    stale_rtc: true,
                    #[cfg(test)]
                    ntp_enabled,
                },
                #[cfg(test)]
                stale_rtc: true,
            };
        }

        match (td_synced, chrony_synced) {
            (Some(false), _) | (_, Some(false)) => Self {
                state: ClockSyncState::WaitingForNtp {
                    #[cfg(test)]
                    stale_rtc: chrony_year_stale,
                    #[cfg(test)]
                    ntp_enabled,
                },
                #[cfg(test)]
                stale_rtc: chrony_year_stale,
            },
            (Some(true), _) | (_, Some(true)) => Self {
                state: ClockSyncState::Synced,
                #[cfg(test)]
                stale_rtc: false,
            },
            (None, None) => {
                if chrony_year_stale {
                    Self {
                        state: ClockSyncState::WaitingForNtp {
                            #[cfg(test)]
                            stale_rtc: true,
                            #[cfg(test)]
                            ntp_enabled,
                        },
                        #[cfg(test)]
                        stale_rtc: true,
                    }
                } else {
                    Self {
                        state: ClockSyncState::Unknown,
                        #[cfg(test)]
                        stale_rtc: false,
                    }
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

#[cfg(any(test, target_os = "linux"))]
fn parse_yes_no(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Extract a 4-digit year (e.g. `1970` or `2026`) from a `timedatectl` or `chronyc` date string.
#[cfg(any(test, target_os = "linux"))]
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
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_timedatectl_show(output: &str) -> TimedatectlInfo {
    let mut info = TimedatectlInfo::default();
    for line in output.lines() {
        let Some((key, val)) = line.trim().split_once('=') else {
            continue;
        };
        match key.trim() {
            "NTPSynchronized" => info.ntp_synchronized = parse_yes_no(val),
            #[cfg(test)]
            "NTP" => info.ntp_enabled = parse_yes_no(val),
            "TimeUSec" => info.time_year = extract_year(val),
            "RTCTimeUSec" if info.time_year.is_none() => info.time_year = extract_year(val),
            _ => {}
        }
    }
    info
}

/// Parse `chronyc tracking` output (`Key : Value` lines).
#[cfg(any(test, target_os = "linux"))]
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
                    .filter(|v| v.is_finite())
                    .map(f64::abs);
            }
            "leap status" => {
                let low = val.to_ascii_lowercase();
                if low.contains("not synchron") || low.contains("unsynchron") {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn chrony_large_offset_is_not_treated_as_synced() {
        // Even with Leap status Normal and stratum 4, a 60-day slewing offset is NOT synced.
        let slewing = "\
Reference ID    : A29FC801 (time.cloudflare.com)
Stratum         : 4
Ref time (UTC)  : Wed Dec 16 12:24:05 2026
System time     : 5155145.123456789 seconds slow of NTP time
Leap status     : Normal
";
        let info = parse_chronyc_tracking(slewing);
        assert_eq!(info.is_synchronized(), Some(false));

        let report = ClockSyncReport::evaluate(None, Some(&info), Some(1_792_281_608));
        assert!(report.is_waiting_for_ntp());
    }
}
