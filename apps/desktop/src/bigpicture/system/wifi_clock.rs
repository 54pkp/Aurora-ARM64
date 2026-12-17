//! Steam Game Mode Wi-Fi profiles, captive portal classification, and cold-boot
//! clock-sync recovery (`ClockGuard`).
//!
//! On Odin 3 handhelds, a cold boot can occasionally reset the RTC to a default
//! `08:00` timestamp / stale year, breaking HTTPS/TLS certificate validation
//! and Steam sign-in. This module keeps a monotonically advancing UTC anchor
//! (`clock_anchor.json`), parses plain HTTP `Date` headers in pure Rust so
//! clock skew can be diagnosed even when TLS fails, and provides a safe
//! `nmcli` Wi-Fi list parser and secret-redacted connection request model.

#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Minimum sane UTC timestamp (`2025-01-01T00:00:00Z`).
/// Any system clock reading earlier than this is treated as an uninitialized
/// or cold-boot-reset RTC.
pub const BUILD_FLOOR_UTC_SECS: u64 = 1_735_689_600;

/// Maximum sane UTC timestamp (`2100-01-01T00:00:00Z`) accepted when persisting
/// or loading `clock_anchor.json` so a corrupt RTC spike never permanently
/// poisons the monotonic anchor.
pub const MAX_SANE_ANCHOR_UTC_SECS: u64 = 4_102_444_800;

/// Default per-endpoint plain-HTTP `Date:` probe timeout in milliseconds.
pub const DEFAULT_HTTP_DATE_PROBE_TIMEOUT_MS: u64 = 1_500;

/// Strict upper bound for any single plain-HTTP `Date:` probe timeout in ms.
pub const MAX_HTTP_DATE_PROBE_TIMEOUT_MS: u64 = 3_000;

/// Multi-region plain-HTTP endpoints whose `Date:` response header can be
/// queried when TLS verification fails due to cold-boot clock skew.
pub const PLAIN_HTTP_DATE_FALLBACK_ENDPOINTS: [&str; 4] = [
    "http://fedoraproject.org/static/hotspot.txt",
    "http://connectivitycheck.gstatic.com/generate_204",
    "http://captive.apple.com/hotspot-detect.html",
    "http://connect.rom.miui.com/generate_204",
];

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

/// Counter used to make sibling temporary files unique during atomic writes.
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Persisted UTC timestamp anchor stored in `clock_anchor.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockAnchor {
    pub last_known_good_utc_secs: u64,
}

/// Result of inspecting the host system clock against the persisted anchor,
/// build floor, and optional plain-HTTP `Date` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockDiagnosis {
    /// System clock is earlier than `anchor - 60s` (e.g. cold-boot RTC reset
    /// to `08:00` or an older year).
    ClockBehindAnchor {
        system_utc_secs: u64,
        anchor_utc_secs: u64,
        behind_secs: u64,
    },
    /// System clock differs from a network HTTP `Date` header by more than 180s.
    ClockSkewedVsNetwork {
        system_utc_secs: u64,
        network_utc_secs: u64,
        /// Signed difference `system_utc_secs - network_utc_secs`.
        delta_secs: i64,
    },
    /// System clock is earlier than [`BUILD_FLOOR_UTC_SECS`] (`2025-01-01`).
    ClockBeforeBuildFloor {
        system_utc_secs: u64,
        floor_utc_secs: u64,
    },
    /// System clock passed all sanity checks.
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
                diagnosis: *self,
                commands: Vec::new(),
                message_zh_cn: "系统时间正常。",
                message_en: "System clock is healthy.",
            }
        } else {
            ClockRecoveryPlan {
                diagnosis: *self,
                commands: vec![
                    ClockSyncCommand::TimedatectlEnableNtp,
                    ClockSyncCommand::RestartSystemdTimesyncd,
                    ClockSyncCommand::ChronycMakestep,
                ],
                message_zh_cn: CLOCK_RECOVERY_MSG_ZH_CN,
                message_en: CLOCK_RECOVERY_MSG_EN,
            }
        }
    }
}

/// Safe, fixed-argument system commands for NTP clock recovery on Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSyncCommand {
    /// `timedatectl set-ntp true`
    TimedatectlEnableNtp,
    /// `systemctl restart systemd-timesyncd`
    RestartSystemdTimesyncd,
    /// `chronyc -a makestep`
    ChronycMakestep,
}

impl ClockSyncCommand {
    /// Executable name (never invoked through a shell).
    pub const fn program(self) -> &'static str {
        match self {
            Self::TimedatectlEnableNtp => "timedatectl",
            Self::RestartSystemdTimesyncd => "systemctl",
            Self::ChronycMakestep => "chronyc",
        }
    }

    /// Fixed argument vector for direct `Command::new(program).args(args)` execution.
    pub const fn args(self) -> &'static [&'static str] {
        match self {
            Self::TimedatectlEnableNtp => &["set-ntp", "true"],
            Self::RestartSystemdTimesyncd => &["restart", "systemd-timesyncd"],
            Self::ChronycMakestep => &["-a", "makestep"],
        }
    }

    /// Human-readable command line for diagnostics and confirmation UI.
    pub fn display_command(self) -> String {
        let mut out = String::from(self.program());
        for arg in self.args() {
            out.push(' ');
            out.push_str(arg);
        }
        out
    }
}

/// Structured recovery plan returned to the Game Mode UI when clock drift is detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockRecoveryPlan {
    pub diagnosis: ClockDiagnosis,
    pub commands: Vec<ClockSyncCommand>,
    pub message_zh_cn: &'static str,
    pub message_en: &'static str,
}

/// Diagnose cold-boot RTC resets and NTP clock drift.
///
/// Precedence:
/// 1. `ClockBehindAnchor` if `anchor` is present and `system_utc_secs < anchor - 60s`.
/// 2. `ClockBeforeBuildFloor` if `system_utc_secs < 2025-01-01T00:00:00Z`.
/// 3. `ClockSkewedVsNetwork` if `http_date_utc_secs` is present and `|system - http_date| > 180s`.
/// 4. `ClockHealthy` otherwise.
pub fn diagnose_clock(
    system_utc_secs: u64,
    anchor: Option<u64>,
    http_date_utc_secs: Option<u64>,
) -> ClockDiagnosis {
    if let Some(anchor_utc_secs) = anchor
        && system_utc_secs < anchor_utc_secs.saturating_sub(ANCHOR_BACKWARD_TOLERANCE_SECS)
    {
        return ClockDiagnosis::ClockBehindAnchor {
            system_utc_secs,
            anchor_utc_secs,
            behind_secs: anchor_utc_secs.saturating_sub(system_utc_secs),
        };
    }

    if system_utc_secs < BUILD_FLOOR_UTC_SECS {
        return ClockDiagnosis::ClockBeforeBuildFloor {
            system_utc_secs,
            floor_utc_secs: BUILD_FLOOR_UTC_SECS,
        };
    }

    if let Some(network_utc_secs) = http_date_utc_secs
        && system_utc_secs.abs_diff(network_utc_secs) > NETWORK_SKEW_TOLERANCE_SECS
    {
        let diff = i128::from(system_utc_secs) - i128::from(network_utc_secs);
        let delta_secs = diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        return ClockDiagnosis::ClockSkewedVsNetwork {
            system_utc_secs,
            network_utc_secs,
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
    /// Resolve Aurora's default local state path for `clock_anchor.json`.
    pub fn default_anchor_path() -> Option<PathBuf> {
        let dirs = directories::ProjectDirs::from("com", "aurora", "aurora")?;
        let base = dirs.state_dir().unwrap_or_else(|| dirs.data_local_dir());
        Some(base.join(CLOCK_ANCHOR_FILENAME))
    }

    /// Create a `ClockGuard` backed by `anchor_path`, loading any existing valid anchor.
    pub fn new(anchor_path: PathBuf) -> Self {
        let last_known_good_utc_secs =
            Self::load_anchor(&anchor_path).map(|a| a.last_known_good_utc_secs);
        Self {
            anchor_path,
            last_known_good_utc_secs,
        }
    }

    /// Return the currently loaded anchor timestamp, if any.
    pub const fn anchor_utc_secs(&self) -> Option<u64> {
        self.last_known_good_utc_secs
    }

    /// Return the path of `clock_anchor.json`.
    pub fn anchor_path(&self) -> &Path {
        &self.anchor_path
    }

    /// Load and parse a `clock_anchor.json` file, returning `None` if missing or invalid.
    pub fn load_anchor(path: &Path) -> Option<ClockAnchor> {
        let raw = fs::read_to_string(path).ok()?;
        let anchor: ClockAnchor = serde_json::from_str(&raw).ok()?;
        (BUILD_FLOOR_UTC_SECS..=MAX_SANE_ANCHOR_UTC_SECS)
            .contains(&anchor.last_known_good_utc_secs)
            .then_some(anchor)
    }

    /// Atomically write `clock_anchor.json` (write to sibling temp file, `sync_all`, rename).
    pub fn save_anchor_atomic(path: &Path, utc_secs: u64) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let payload = serde_json::to_vec_pretty(&ClockAnchor {
            last_known_good_utc_secs: utc_secs,
        })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let pid = std::process::id();
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(CLOCK_ANCHOR_FILENAME);
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));

        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        #[cfg(windows)]
        {
            // Windows `rename` fails when the destination already exists.
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }

        #[cfg(not(windows))]
        {
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }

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

    /// Run [`diagnose_clock`] using this guard's loaded anchor.
    pub fn diagnose(
        &self,
        system_utc_secs: u64,
        http_date_utc_secs: Option<u64>,
    ) -> ClockDiagnosis {
        diagnose_clock(
            system_utc_secs,
            self.last_known_good_utc_secs,
            http_date_utc_secs,
        )
    }

    /// Run [`diagnose_clock`] using this guard's loaded anchor and a
    /// multi-endpoint plain-HTTP `Date:` header fallback across `raw_http_responses`.
    pub fn diagnose_with_http_responses(
        &self,
        system_utc_secs: u64,
        raw_http_responses: &[&str],
    ) -> ClockDiagnosis {
        let network_utc = parse_http_date_from_multi_endpoints(raw_http_responses);
        self.diagnose(system_utc_secs, network_utc)
    }
}

/// Extract and parse the `Date:` header from raw HTTP response headers into
/// Unix UTC seconds. Stops at the blank line separating headers from body.
pub fn parse_http_date_from_headers(raw_headers: &str) -> Option<u64> {
    for raw_line in raw_headers.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("date")
            && let Some(utc) = parse_http_date_utc_secs(value.trim())
        {
            return Some(utc);
        }
    }
    None
}

/// Multi-endpoint plain-HTTP `Date:` fallback parser.
///
/// Prefers the first response whose parsed `Date:` header is at least
/// [`BUILD_FLOOR_UTC_SECS`] (ignoring captive-portal or stale-router responses
/// stuck at 1970/2020), falling back to the first parseable timestamp if all
/// responses predate the build floor.
pub fn parse_http_date_from_multi_endpoints(raw_responses: &[&str]) -> Option<u64> {
    let mut fallback: Option<u64> = None;
    for raw in raw_responses {
        if let Some(utc) = parse_http_date_from_headers(raw) {
            if utc >= BUILD_FLOOR_UTC_SECS {
                return Some(utc);
            }
            if fallback.is_none() {
                fallback = Some(utc);
            }
        }
    }
    fallback
}

/// Parse an RFC 2822 / HTTP `Date` header value into UTC Unix seconds in pure Rust.
///
/// Supports standard IMF-fixdate (`Thu, 17 Dec 2026 04:10:00 GMT`), UTC, and
/// RFC 2822 numeric timezone offsets (`+0800`, `-0500`), with or without a
/// leading weekday prefix. Rejects invalid calendar dates (such as Feb 29 on
/// non-leap years) and out-of-range times.
pub fn parse_http_date_utc_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Optional weekday prefix, e.g. "Thu, 17 Dec 2026 04:10:00 GMT".
    let rest = if let Some((dow, after_comma)) = trimmed.split_once(',') {
        if !is_valid_weekday(dow.trim()) {
            return None;
        }
        after_comma.trim()
    } else {
        trimmed
    };

    let mut parts = rest.split_whitespace();
    let day_str = parts.next()?;
    let month_str = parts.next()?;
    let year_str = parts.next()?;
    let time_str = parts.next()?;
    let tz_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let day = parse_u32_exact_digits(day_str, 1, 2)?;
    let month = parse_month_abbrev(month_str)?;
    let year = parse_u32_exact_digits(year_str, 4, 4)? as i64;
    if year < 1970 {
        return None;
    }

    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return None;
    }

    let (hour, minute, second) = parse_hms(time_str)?;
    let tz_offset_secs = parse_tz_offset_secs(tz_str)?;

    let days = days_from_civil(year, month, day);
    let local_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600)?
        .checked_add(i64::from(minute) * 60)?
        .checked_add(i64::from(second))?;

    // RFC 2822 offset `+0800` means local time is 8h ahead of UTC, so UTC = local - offset.
    let utc_secs = local_secs.checked_sub(tz_offset_secs)?;
    u64::try_from(utc_secs).ok()
}

fn is_valid_weekday(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun"
    )
}

fn parse_month_abbrev(s: &str) -> Option<u32> {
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

fn parse_u32_exact_digits(s: &str, min_len: usize, max_len: usize) -> Option<u32> {
    if s.len() < min_len || s.len() > max_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_hms(s: &str) -> Option<(u32, u32, u32)> {
    let mut parts = s.split(':');
    let h = parse_u32_exact_digits(parts.next()?, 2, 2)?;
    let m = parse_u32_exact_digits(parts.next()?, 2, 2)?;
    let sec = parse_u32_exact_digits(parts.next()?, 2, 2)?;
    if parts.next().is_some() || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    Some((h, m, sec))
}

fn parse_tz_offset_secs(s: &str) -> Option<i64> {
    if s.eq_ignore_ascii_case("GMT")
        || s.eq_ignore_ascii_case("UTC")
        || s.eq_ignore_ascii_case("UT")
        || s.eq_ignore_ascii_case("Z")
    {
        return Some(0);
    }
    let bytes = s.as_bytes();
    if bytes.len() == 5 && (bytes[0] == b'+' || bytes[0] == b'-') {
        let sign: i64 = if bytes[0] == b'+' { 1 } else { -1 };
        let hh = parse_u32_exact_digits(&s[1..3], 2, 2)? as i64;
        let mm = parse_u32_exact_digits(&s[3..5], 2, 2)? as i64;
        if hh > 23 || mm > 59 {
            return None;
        }
        return Some(sign * (hh * 3_600 + mm * 60));
    }
    None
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

/// Howard Hinnant's civil-to-days algorithm: days since `1970-01-01`.
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// Steam Game Mode Wi-Fi Profiles & Captive Portal Model
// ---------------------------------------------------------------------------

/// Wi-Fi security classification for Steam Game Mode network lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WifiSecurity {
    Open,
    Wpa2,
    Wpa3,
    Enterprise,
}

impl WifiSecurity {
    /// Parse an `nmcli` `SECURITY` field (e.g. `""`, `"--"`, `"WPA2"`, `"WPA2 WPA3"`,
    /// `"WPA2 802.1X"`, `"SAE"`).
    pub fn from_nmcli(raw: &str) -> Self {
        let upper = raw.trim().to_ascii_uppercase();
        if upper.is_empty() || upper == "--" || upper == "NONE" {
            return Self::Open;
        }
        if upper.contains("802.1X") || upper.contains("EAP") || upper.contains("ENTERPRISE") {
            return Self::Enterprise;
        }
        if upper.contains("WPA3") || upper.contains("SAE") {
            return Self::Wpa3;
        }
        if upper.contains("WPA") || upper.contains("WEP") || upper.contains("RSN") {
            return Self::Wpa2;
        }
        Self::Open
    }

    /// Returns `true` when connecting to this network requires credentials.
    pub const fn requires_passphrase(self) -> bool {
        !matches!(self, Self::Open)
    }
}

/// A scanned or saved Wi-Fi network entry rendered in Steam Game Mode settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub bssid: Option<String>,
    /// Signal strength clamped to `0..=100`.
    pub signal_pct: u8,
    pub frequency_mhz: Option<u32>,
    pub security: WifiSecurity,
    pub saved: bool,
    pub connected: bool,
    pub hidden: bool,
}

impl WifiNetwork {
    /// Human-readable radio band derived from `frequency_mhz`.
    pub const fn band_label(&self) -> Option<&'static str> {
        match self.frequency_mhz {
            Some(2400..=2500) => Some("2.4 GHz"),
            Some(5000..=5900) => Some("5 GHz"),
            Some(5925..=7125) => Some("6 GHz"),
            _ => None,
        }
    }
}

/// Split a single `nmcli -t` (terse mode) line into unescaped fields.
///
/// In terse mode, `nmcli` delimits fields with `:` and escapes literal colons
/// as `\:` and literal backslashes as `\\`.
pub fn split_nmcli_terse_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut escaped = false;

    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }

    if escaped {
        current.push('\\');
    }
    fields.push(current);
    fields
}

/// Parse an `nmcli` frequency field such as `"5180 MHz"` or `"2437"`.
fn parse_nmcli_freq_mhz(raw: &str) -> Option<u32> {
    let token = raw.split_whitespace().next()?;
    token.parse::<u32>().ok().filter(|&mhz| mhz > 0)
}

/// Parse output from `nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY,FREQ device wifi list`,
/// mark networks present in `saved_ssids`, deduplicate repeated SSIDs (keeping the
/// strongest signal / active AP), and sort for Game Mode display.
pub fn parse_nmcli_wifi_list(output: &str, saved_ssids: &[&str]) -> Vec<WifiNetwork> {
    let mut parsed = Vec::new();

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let fields = split_nmcli_terse_fields(line);
        if fields.len() < 5 {
            continue;
        }

        let connected = fields[0].trim() == "*";
        let ssid = fields[1].clone();
        let hidden = ssid.is_empty();
        let Ok(raw_signal) = fields[2].trim().parse::<u8>() else {
            continue;
        };
        let signal_pct = raw_signal.min(100);
        let security = WifiSecurity::from_nmcli(&fields[3]);
        let frequency_mhz = parse_nmcli_freq_mhz(&fields[4]);
        let saved = connected || (!hidden && saved_ssids.iter().any(|&s| s == ssid));

        parsed.push(WifiNetwork {
            ssid,
            bssid: None,
            signal_pct,
            frequency_mhz,
            security,
            saved,
            connected,
            hidden,
        });
    }

    deduplicate_and_sort_networks(parsed)
}

/// Deduplicate Wi-Fi scan results by SSID (preserving the active connection and
/// strongest signal across mesh / dual-band BSSIDs) and sort them for Game Mode UI:
/// connected first, then saved, then visible before hidden, then signal descending,
/// then SSID ascending.
pub fn deduplicate_and_sort_networks(networks: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();
    let mut hidden_entries: Vec<WifiNetwork> = Vec::new();

    for mut net in networks {
        net.signal_pct = net.signal_pct.min(100);
        if net.hidden || net.ssid.is_empty() {
            net.hidden = true;
            // Deduplicate identical hidden entries by (bssid, frequency_mhz, security).
            if let Some(existing) = hidden_entries.iter_mut().find(|h| {
                h.bssid == net.bssid
                    && h.frequency_mhz == net.frequency_mhz
                    && h.security == net.security
            }) {
                existing.connected |= net.connected;
                existing.saved |= net.saved;
                if net.signal_pct > existing.signal_pct {
                    existing.signal_pct = net.signal_pct;
                }
            } else {
                hidden_entries.push(net);
            }
            continue;
        }

        match by_ssid.get_mut(&net.ssid) {
            Some(existing) => {
                let prefer_new_meta = (net.connected && !existing.connected)
                    || (net.connected == existing.connected
                        && net.signal_pct > existing.signal_pct);
                let combined_signal = existing.signal_pct.max(net.signal_pct);
                let combined_connected = existing.connected || net.connected;
                let combined_saved = existing.saved || net.saved;

                if prefer_new_meta {
                    existing.bssid = net.bssid;
                    existing.frequency_mhz = net.frequency_mhz;
                    existing.security = net.security;
                }
                existing.signal_pct = combined_signal;
                existing.connected = combined_connected;
                existing.saved = combined_saved;
            }
            None => {
                by_ssid.insert(net.ssid.clone(), net);
            }
        }
    }

    let mut result: Vec<WifiNetwork> = by_ssid.into_values().collect();
    result.extend(hidden_entries);

    result.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.saved.cmp(&a.saved))
            .then_with(|| a.hidden.cmp(&b.hidden))
            .then_with(|| b.signal_pct.cmp(&a.signal_pct))
            .then_with(|| a.ssid.cmp(&b.ssid))
            .then_with(|| b.frequency_mhz.cmp(&a.frequency_mhz))
    });

    result
}

/// Network / captive-portal state exposed to Steam Game Mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptivePortalState {
    Connected,
    CaptivePortalDetected { portal_url: String },
    Offline,
    ClockSkewBlockingTls,
}

/// Classify network connectivity from a plain-HTTP captive-portal probe and
/// optional TLS/clock diagnosis.
pub fn classify_captive_portal(
    http_status: Option<u16>,
    redirect_location: Option<&str>,
    tls_failed: bool,
    clock_diagnosis: &ClockDiagnosis,
) -> CaptivePortalState {
    if let Some(status) = http_status {
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(url) = redirect_location.map(str::trim).filter(|u| !u.is_empty())
        {
            return CaptivePortalState::CaptivePortalDetected {
                portal_url: url.to_string(),
            };
        }
        if status == 200
            && let Some(url) = redirect_location.map(str::trim).filter(|u| !u.is_empty())
        {
            return CaptivePortalState::CaptivePortalDetected {
                portal_url: url.to_string(),
            };
        }
    }

    if tls_failed && !clock_diagnosis.is_healthy() {
        return CaptivePortalState::ClockSkewBlockingTls;
    }

    match http_status {
        Some(204) => CaptivePortalState::Connected,
        _ => CaptivePortalState::Offline,
    }
}

/// Wi-Fi connection request whose [`fmt::Debug`] implementation always redacts
/// the passphrase so secrets are never written to logs or crash reports.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiConnectRequest {
    pub ssid: String,
    pub security: WifiSecurity,
    pub hidden: bool,
    passphrase: Option<String>,
}

impl WifiConnectRequest {
    /// Create a new Wi-Fi connection request.
    pub fn new(
        ssid: impl Into<String>,
        security: WifiSecurity,
        passphrase: Option<String>,
        hidden: bool,
    ) -> Self {
        Self {
            ssid: ssid.into(),
            security,
            hidden,
            passphrase,
        }
    }

    /// Access the passphrase when handing credentials directly to NetworkManager.
    pub fn passphrase(&self) -> Option<&str> {
        self.passphrase.as_deref()
    }

    /// Returns `true` if a non-empty passphrase was supplied.
    pub fn has_passphrase(&self) -> bool {
        self.passphrase.as_deref().is_some_and(|p| !p.is_empty())
    }
}

impl fmt::Debug for WifiConnectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiConnectRequest")
            .field("ssid", &self.ssid)
            .field("security", &self.security)
            .field("hidden", &self.hidden)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_cold_boot_0800_reset_detected_against_anchor() {
        // Odin 3 cold-boot RTC reset: 1970-01-01 08:00 CST == 1970-01-01 00:00:00 UTC (0s)
        // or 1970-01-01 08:00:00 UTC (28_800s), while anchor was 2026-12-17 04:10:00 UTC.
        let anchor = parse_http_date_utc_secs("Thu, 17 Dec 2026 04:10:00 GMT").unwrap();
        let reset_rtc_utc = 28_800; // 1970-01-01 08:00:00 UTC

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
        assert_eq!(plan.message_zh_cn, CLOCK_RECOVERY_MSG_ZH_CN);
        assert_eq!(
            plan.commands,
            vec![
                ClockSyncCommand::TimedatectlEnableNtp,
                ClockSyncCommand::RestartSystemdTimesyncd,
                ClockSyncCommand::ChronycMakestep,
            ]
        );
        assert_eq!(
            plan.commands[0].display_command(),
            "timedatectl set-ntp true"
        );
        assert_eq!(
            plan.commands[1].display_command(),
            "systemctl restart systemd-timesyncd"
        );
        assert_eq!(plan.commands[2].display_command(), "chronyc -a makestep");
    }

    #[test]
    fn clock_before_build_floor_without_anchor() {
        // First boot with no anchor yet and RTC reset to 2020-01-01 08:00:00 UTC.
        let rtc_2020 = parse_http_date_utc_secs("Wed, 01 Jan 2020 08:00:00 GMT").unwrap();
        let diag = diagnose_clock(rtc_2020, None, None);
        assert_eq!(
            diag,
            ClockDiagnosis::ClockBeforeBuildFloor {
                system_utc_secs: rtc_2020,
                floor_utc_secs: BUILD_FLOOR_UTC_SECS,
            }
        );
    }

    #[test]
    fn clock_skew_vs_network_and_healthy_tolerances() {
        let net = parse_http_date_utc_secs("Thu, 17 Dec 2026 04:10:00 GMT").unwrap();
        let anchor = net - 3_600;

        // Within 60s behind anchor and 180s of network => healthy.
        assert_eq!(
            diagnose_clock(net + 180, Some(anchor), Some(net)),
            ClockDiagnosis::ClockHealthy
        );
        assert_eq!(
            diagnose_clock(anchor - 60, Some(anchor), None),
            ClockDiagnosis::ClockHealthy
        );

        // 181s ahead of network => skewed.
        assert_eq!(
            diagnose_clock(net + 181, Some(anchor), Some(net)),
            ClockDiagnosis::ClockSkewedVsNetwork {
                system_utc_secs: net + 181,
                network_utc_secs: net,
                delta_secs: 181,
            }
        );

        // 240s behind network (but still ahead of anchor) => skewed with negative delta.
        assert_eq!(
            diagnose_clock(net - 240, Some(anchor), Some(net)),
            ClockDiagnosis::ClockSkewedVsNetwork {
                system_utc_secs: net - 240,
                network_utc_secs: net,
                delta_secs: -240,
            }
        );
    }

    #[test]
    fn clock_guard_atomic_persistence_and_monotonic_advance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join(CLOCK_ANCHOR_FILENAME);

        let mut guard = ClockGuard::new(path.clone());
        assert_eq!(guard.anchor_utc_secs(), None);

        // Refuses to persist a pre-build-floor timestamp (e.g. cold-boot 08:00 reset).
        assert!(!guard.record_known_good(28_800).unwrap());
        assert!(!path.exists());

        // Persists valid timestamp atomically.
        let t1 = 1_797_480_600; // 2026-12-17 04:10:00 UTC
        assert!(guard.record_known_good(t1).unwrap());
        assert_eq!(guard.anchor_utc_secs(), Some(t1));

        // Does not regress anchor on older timestamp.
        assert!(!guard.record_known_good(t1 - 120).unwrap());

        // Advances on newer timestamp and survives reload.
        let t2 = t1 + 600;
        assert!(guard.record_known_good(t2).unwrap());
        let reloaded = ClockGuard::new(path);
        assert_eq!(reloaded.anchor_utc_secs(), Some(t2));
    }

    #[test]
    fn http_date_parsing_valid_leap_years_and_invalid_dates() {
        assert_eq!(
            parse_http_date_utc_secs("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(0)
        );
        assert_eq!(
            parse_http_date_utc_secs("Wed, 01 Jan 2025 00:00:00 GMT"),
            Some(BUILD_FLOOR_UTC_SECS)
        );
        assert_eq!(
            parse_http_date_utc_secs("Thu, 17 Dec 2026 04:10:00 GMT"),
            Some(1_797_480_600)
        );
        // RFC 2822 numeric offset (+0800 -> UTC is 8 hours earlier).
        assert_eq!(
            parse_http_date_utc_secs("Thu, 17 Dec 2026 12:10:00 +0800"),
            Some(1_797_480_600)
        );
        // Valid leap years: 2000 (div by 400) and 2024 (div by 4).
        assert!(parse_http_date_utc_secs("Tue, 29 Feb 2000 12:00:00 GMT").is_some());
        assert!(parse_http_date_utc_secs("Thu, 29 Feb 2024 23:59:59 GMT").is_some());

        // Invalid leap years: 2025 (non-leap) and 2100 (century not div by 400).
        assert_eq!(
            parse_http_date_utc_secs("Sat, 29 Feb 2025 12:00:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_utc_secs("Mon, 29 Feb 2100 12:00:00 GMT"),
            None
        );

        // Invalid calendar / time / syntax cases.
        assert_eq!(
            parse_http_date_utc_secs("Wed, 31 Apr 2026 12:00:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_utc_secs("Thu, 17 Dec 2026 24:00:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_utc_secs("Thu, 17 Dec 2026 04:60:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_utc_secs("Foo, 17 Dec 2026 04:10:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_utc_secs("Thu, 17 Foo 2026 04:10:00 GMT"),
            None
        );
        assert_eq!(parse_http_date_utc_secs("not-a-date"), None);
    }

    #[test]
    fn nmcli_escaped_colon_parsing_dedup_and_signal_sorting() {
        let nmcli_out = "\
 :Cafe\\:Free\\:WiFi:42:--:2437 MHz\n\
 :Home\\:5G:65:WPA2 WPA3:5180 MHz\n\
*:Home\\:5G:58:WPA2 WPA3:5220 MHz\n\
 :Office\\:Corp:88:WPA2 802.1X:5745 MHz\n\
 :Backslash\\\\Net:75:WPA2:2412 MHz\n\
 :SavedWeak:30:WPA2:2462 MHz\n\
 :SavedWeak:55:WPA2:5180 MHz\n\
 ::91:WPA2:5240 MHz\n";

        let nets = parse_nmcli_wifi_list(nmcli_out, &["SavedWeak"]);

        // 6 unique entries: Home:5G (connected), SavedWeak (saved), Office:Corp,
        // Backslash\Net, Cafe:Free:WiFi, and 1 hidden network (sorted last).
        assert_eq!(nets.len(), 6);

        // 1. Connected network first, with unescaped colons and max signal preserved.
        assert_eq!(nets[0].ssid, "Home:5G");
        assert!(nets[0].connected);
        assert!(nets[0].saved);
        assert_eq!(nets[0].signal_pct, 65);
        assert_eq!(nets[0].security, WifiSecurity::Wpa3);
        assert_eq!(nets[0].frequency_mhz, Some(5220));
        assert_eq!(nets[0].band_label(), Some("5 GHz"));

        // 2. Saved network next, deduplicated to stronger 5GHz AP.
        assert_eq!(nets[1].ssid, "SavedWeak");
        assert!(!nets[1].connected);
        assert!(nets[1].saved);
        assert_eq!(nets[1].signal_pct, 55);
        assert_eq!(nets[1].frequency_mhz, Some(5180));

        // 3. Unsaved visible networks sorted by signal descending.
        assert_eq!(nets[2].ssid, "Office:Corp");
        assert_eq!(nets[2].security, WifiSecurity::Enterprise);
        assert_eq!(nets[2].signal_pct, 88);

        assert_eq!(nets[3].ssid, "Backslash\\Net");
        assert_eq!(nets[3].security, WifiSecurity::Wpa2);
        assert_eq!(nets[3].signal_pct, 75);

        assert_eq!(nets[4].ssid, "Cafe:Free:WiFi");
        assert_eq!(nets[4].security, WifiSecurity::Open);
        assert_eq!(nets[4].signal_pct, 42);

        // 4. Hidden network last despite high signal.
        assert!(nets[5].hidden);
        assert_eq!(nets[5].ssid, "");
        assert_eq!(nets[5].signal_pct, 91);
    }

    #[test]
    fn captive_portal_and_clock_skew_classification() {
        let healthy = ClockDiagnosis::ClockHealthy;
        let reset = ClockDiagnosis::ClockBeforeBuildFloor {
            system_utc_secs: 28_800,
            floor_utc_secs: BUILD_FLOOR_UTC_SECS,
        };

        assert_eq!(
            classify_captive_portal(Some(204), None, false, &healthy),
            CaptivePortalState::Connected
        );
        assert_eq!(
            classify_captive_portal(
                Some(302),
                Some("http://portal.hotel.local/login"),
                false,
                &healthy
            ),
            CaptivePortalState::CaptivePortalDetected {
                portal_url: "http://portal.hotel.local/login".to_string(),
            }
        );
        // Plain HTTP probe reached internet (204), but TLS failed due to cold-boot clock reset.
        assert_eq!(
            classify_captive_portal(Some(204), None, true, &reset),
            CaptivePortalState::ClockSkewBlockingTls
        );
        assert_eq!(
            classify_captive_portal(None, None, false, &healthy),
            CaptivePortalState::Offline
        );
    }

    #[test]
    fn wifi_connect_request_redacts_passphrase_in_debug() {
        let secret = "SuperSecret-Odin3-Passphrase!99";
        let req = WifiConnectRequest::new(
            "Home:5G",
            WifiSecurity::Wpa3,
            Some(secret.to_string()),
            false,
        );

        let dbg_compact = format!("{req:?}");
        let dbg_pretty = format!("{req:#?}");

        assert!(!dbg_compact.contains(secret));
        assert!(!dbg_pretty.contains(secret));
        assert!(dbg_compact.contains("<redacted>"));
        assert!(dbg_compact.contains("Home:5G"));
        assert_eq!(req.passphrase(), Some(secret));
        assert!(req.has_passphrase());

        let open_req = WifiConnectRequest::new("Cafe:Free", WifiSecurity::Open, None, false);
        assert!(!open_req.has_passphrase());
        assert!(format!("{open_req:?}").contains("None"));
    }

    #[test]
    fn clock_guard_rejects_corrupt_far_future_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CLOCK_ANCHOR_FILENAME);
        let mut guard = ClockGuard::new(path.clone());

        // Reject absurd future timestamp past 2100 so a corrupt RTC never poisons anchor.
        assert!(!guard.record_known_good(MAX_SANE_ANCHOR_UTC_SECS + 1).unwrap());
        assert_eq!(guard.anchor_utc_secs(), None);
        assert!(!path.exists());

        // Even if written on disk manually, load_anchor refuses it.
        ClockGuard::save_anchor_atomic(&path, MAX_SANE_ANCHOR_UTC_SECS + 3600).unwrap();
        assert_eq!(ClockGuard::load_anchor(&path), None);
    }

    #[test]
    fn multi_endpoint_http_date_header_fallback_skips_stale_and_body_dates() {
        assert_eq!(PLAIN_HTTP_DATE_FALLBACK_ENDPOINTS.len(), 4);
        assert!(DEFAULT_HTTP_DATE_PROBE_TIMEOUT_MS <= MAX_HTTP_DATE_PROBE_TIMEOUT_MS);

        let body_only = "HTTP/1.1 200 OK\r\n\r\nDate: Thu, 17 Dec 2026 04:10:00 GMT\r\n";
        assert_eq!(parse_http_date_from_headers(body_only), None);

        let stale_router = "HTTP/1.1 302 Found\r\nDate: Thu, 01 Jan 1970 08:00:00 GMT\r\n\r\n";
        let valid_resp = "HTTP/1.1 204 No Content\r\nDate: Thu, 17 Dec 2026 04:10:00 Z\r\n\r\n";
        assert_eq!(
            parse_http_date_from_multi_endpoints(&[body_only, stale_router, valid_resp]),
            Some(1_797_480_600)
        );

        let dir = tempfile::tempdir().unwrap();
        let guard = ClockGuard::new(dir.path().join(CLOCK_ANCHOR_FILENAME));
        // Local clock stuck at 2026-10-18 00:00:08 UTC (Odin 3 cold-boot epoch) with no anchor yet.
        let cold_boot_utc = 1_792_281_608;
        let diag = guard.diagnose_with_http_responses(cold_boot_utc, &[body_only, stale_router, valid_resp]);
        assert_eq!(
            diag,
            ClockDiagnosis::ClockSkewedVsNetwork {
                system_utc_secs: cold_boot_utc,
                network_utc_secs: 1_797_480_600,
                delta_secs: cold_boot_utc as i64 - 1_797_480_600,
            }
        );
    }
}
