//! Cold-boot NTP clock-sync diagnostics (`timedatectl show` & `chronyc tracking`).
//!
//! Strictly read-only and observational: never disconnects, toggles, or mutates
//! network interfaces or the system clock.

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) mod default_network_details;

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

        if stale_rtc || chrony_year_stale {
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
            (None, None) => Self {
                state: ClockSyncState::Unknown,
                #[cfg(test)]
                stale_rtc: false,
            },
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
                    // Preserve a reported nonfinite measurement so the
                    // synchronization gate rejects it instead of treating
                    // contradictory evidence as an omitted field.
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

// ---------------------------------------------------------------------------
// Portable Wi-Fi Network Manager structs, parsers, validators & nmcli builders
// ---------------------------------------------------------------------------

/// Maximum IEEE 802.11 SSID length in bytes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MAX_WIFI_SSID_BYTES: usize = 32;
/// Minimum WPA2/WPA3 PSK passphrase length in bytes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MIN_WIFI_PSK_BYTES: usize = 8;
/// Maximum WPA2/WPA3 PSK length in bytes (63 ASCII passphrase or 64 hex key).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MAX_WIFI_PSK_BYTES: usize = 64;

/// Security mode advertised by a scanned Wi-Fi access point.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum WifiSecurity {
    Open,
    Wep,
    Wpa2,
    Wpa3,
    Enterprise,
    #[default]
    Unknown,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiSecurity {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "--" {
            return Self::Open;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.contains("802.1X") || upper.contains("EAP") {
            Self::Enterprise
        } else if upper.contains("WPA3") || upper.contains("SAE") {
            Self::Wpa3
        } else if upper.contains("WPA2") || upper.contains("WPA1") || upper.contains("WPA") {
            Self::Wpa2
        } else if upper.contains("WEP") {
            Self::Wep
        } else {
            Self::Unknown
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Wep => "WEP",
            Self::Wpa2 => "WPA2",
            Self::Wpa3 => "WPA3",
            Self::Enterprise => "Enterprise",
            Self::Unknown => "Secured",
        }
    }

    pub(crate) const fn requires_password(self) -> bool {
        !matches!(self, Self::Open)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) const fn nmcli_key_mgmt(self) -> &'static str {
        match self {
            Self::Wpa3 => "sae",
            _ => "wpa-psk",
        }
    }
}

/// RF frequency band of a scanned Wi-Fi access point.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum WifiBand {
    Ghz24,
    Ghz5,
    Ghz6,
    #[default]
    Unknown,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiBand {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn from_freq_str(raw: &str) -> Self {
        let mhz = raw
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u32>().ok())
            .unwrap_or(0);
        match mhz {
            2400..=2500 => Self::Ghz24,
            4900..=5900 => Self::Ghz5,
            5925..=7125 => Self::Ghz6,
            _ => Self::Unknown,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Ghz24 => "2.4 GHz",
            Self::Ghz5 => "5 GHz",
            Self::Ghz6 => "6 GHz",
            Self::Unknown => "",
        }
    }
}

/// Nearby Wi-Fi network discovered by `nmcli dev wifi list`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WifiNetwork {
    pub(crate) ssid: String,
    pub(crate) bssid: String,
    /// NM signal percent, if this exact scan row returned a valid reading.
    pub(crate) signal: Option<u8>,
    pub(crate) band: WifiBand,
    pub(crate) security: WifiSecurity,
    pub(crate) in_use: bool,
    pub(crate) saved: bool,
    pub(crate) saved_uuid: Option<String>,
}

/// Saved Wi-Fi connection profile from `nmcli connection show`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedWifiNetwork {
    pub(crate) name: String,
    pub(crate) uuid: String,
    pub(crate) active: bool,
}

/// Independent local-station PHY rates (decimal kbit/s), not throughput,
/// advertised AP caps or the single NetworkManager Bitrate observation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WifiLinkRates {
    pub(crate) tx_kbps: Option<u64>,
    pub(crate) rx_kbps: Option<u64>,
}

/// Active Wi-Fi interface IP/gateway/DNS details from `nmcli device show`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WifiConnectionDetail {
    pub(crate) device: String,
    pub(crate) ssid: String,
    pub(crate) ip4_address: String,
    pub(crate) gateway: String,
    pub(crate) dns: Vec<String>,
    // Set only along the scoped read path, never by legacy list consumers.
    pub(crate) dns_report_complete: bool,
    /// Only the scoped worker may populate this. The legacy nmcli parser,
    /// profile/picker paths, and test defaults never supply directional rates.
    pub(crate) directional_link_rates: Option<WifiLinkRates>,
}

/// Only the NetworkManager profile's declared proxy mode. Automatic is not
/// proof that a PAC runner or the application's HTTP client uses a proxy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HttpProxyState {
    #[default]
    Unknown,
    NotConfigured,
    Automatic,
}

/// Fresh readback from one stable NetworkManager service/device/activation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WifiNetworkDetails {
    pub(crate) detail: WifiConnectionDetail,
    pub(crate) proxy: HttpProxyState,
}

// Pure readback host address ranking, shared by the scoped Wi-Fi producer
// and display. A useful local address is not a connectivity result.
// DNS and default-route gateway still have their own validation.
pub(crate) fn ipv4_host_rank(value: &str) -> Option<u8> {
    let (literal, prefix) = if let Some((literal, bits)) = value.split_once('/') {
        if !bits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (literal, Some(bits.parse::<u8>().ok().filter(|&bits| bits <= 32)?))
    } else {
        (value, None)
    };
    let ip = literal.parse::<std::net::Ipv4Addr>().ok()?;
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.is_broadcast() {
        return None;
    }
    // A prefix can establish a directed broadcast; /31 and /32 have no
    // such host slot. Do not infer a subnet from a bare address.
    if let Some(bits @ 0..=30) = prefix {
        let host_mask = u32::MAX >> bits;
        if u32::from(ip) & host_mask == host_mask {
            return None;
        }
    }
    Some(u8::from(!ip.is_link_local()))
}

/// NetworkManager's per-device, per-family reachability, not a transport
/// route, saved Wi-Fi preference, or Steam session assertion.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WifiReachability {
    #[default]
    Unknown,
    NoInternet,
    Portal,
    Limited,
    Full,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiReachability {
    fn classify(values: [Option<u8>; 2]) -> Self {
        if values.contains(&Some(4)) { Self::Full }
        else if values == [Some(1), Some(1)] { Self::NoInternet }
        else if values.contains(&Some(2)) { Self::Portal }
        else if values.contains(&Some(3)) { Self::Limited }
        else { Self::Unknown }
    }
}

/// Network Details reads AP and routes as one indivisible publication.
/// The identity witness authorizes this sample but is kept on the worker.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopedWifiReadback {
    pub(crate) network: WifiNetworkDetails,
    pub(crate) ap: Option<WifiBroadcast>,
    pub(crate) ipv6: WifiIpv6Readback,
    /// Negotiated device bitrate from the same witnessed association, in decimal kbit/s.
    pub(crate) link_rate_kbps: Option<u64>,
    /// Same-interface, same-activation, before/after validated observation.
    pub(crate) reachability: WifiReachability,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ScopedWifiReadback {
    /// Only a sample started strictly after this visit opened can supply
    /// addresses. Keep the same cache entry available to the Internet root.
    pub(crate) fn for_visit(
        receipt: Option<&(Self, std::time::Instant)>, opened: std::time::Instant,
    ) -> Option<&Self> {
        receipt.filter(|(_, sampled_at)| *sampled_at > opened).map(|(network, _)| network)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WifiBroadcast {
    pub(crate) ssid: String,
    pub(crate) signal: Option<u8>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct WifiIpv6Readback {
    pub(crate) address: Option<(std::net::Ipv6Addr, u8)>,
    pub(crate) gateway: Option<std::net::Ipv6Addr>,
}

/// Address scope only, never a probe or proof of Internet access. A globally
/// scoped unicast outranks ULA and link-local addresses for the single address
/// shown by the existing readout. IPv4-mapped literals are not native IPv6.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ipv6_scope_rank(ip: std::net::Ipv6Addr) -> Option<u8> {
    if ip.is_unspecified() || ip.is_multicast() || ip.is_loopback()
        || ip.to_ipv4_mapped().is_some() { return None; }
    Some(if ip.segments()[0] & 0xe000 == 0x2000 { 2 }
        else if ip.is_unicast_link_local() { 0 } else { 1 })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiIpv6Readback {
    fn has_global_address(&self) -> bool {
        self.address.is_some_and(|(ip, bits)| bits <= 128 && ipv6_scope_rank(ip) == Some(2))
    }
}

/// One sample of the configuration/route owning objects. Equality includes
/// the AP object, not its name, so same-name roaming cannot stitch a group.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WifiRouteWitness {
    pub(super) ap: Option<String>,
    pub(super) ip4: Option<String>,
    pub(super) ip6: Option<String>,
    pub(super) default4: bool,
    pub(super) default6: bool,
    pub(super) connectivity: [Option<u8>; 2],
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiRouteWitness {
    pub(super) fn same_routes(&self, closing: &Self) -> bool {
        self.ap == closing.ap && self.ip4 == closing.ip4 && self.ip6 == closing.ip6
            && self.default4 == closing.default4 && self.default6 == closing.default6
    }

    pub(super) fn stable_reachability(&self, closing: &Self,
        detail: &WifiConnectionDetail, ipv6: &WifiIpv6Readback) -> WifiReachability {
        if self.ap.is_none() || !self.same_routes(closing) || self.connectivity != closing.connectivity {
            return WifiReachability::Unknown;
        }
        // The same actual address family must prove both a usable address and
        // the sampled NM connectivity. The bare config object can persist
        // with no address or link-local-only DHCP after a transition. A
        // positive v4 result must never borrow v6's valid address, or vice
        // versa. Preserve explicit negative observations and unknowns.
        let mut values = self.connectivity;
        let v4 = ipv4_host_rank(&detail.ip4_address);
        let v6 = ipv6.address.and_then(|(ip,bits)|
            (bits<=128).then(|| ipv6_scope_rank(ip)).flatten());
        let usable = [self.ip4.is_some() && v4.is_some(), self.ip6.is_some() && v6.is_some()];
        for (value, present) in values.iter_mut().zip(usable) {
            if !present && matches!(*value, Some(2..=4)) { *value = None; }
        }
        // Link-local IPv4 or link-local/ULA-only IPv6 are real local
        // addresses, not independent evidence of full Internet reachability.
        // A non-link-local private IPv4 is perfectly valid behind NAT;
        // the actual per-interface NM observation (not a gateway guess)
        // is still required. Do not infer reachability from default4/6.
        if values[0] == Some(4) && v4 != Some(1) { values[0] = None; }
        if values[1] == Some(4) && !ipv6.has_global_address() { values[1] = None; }
        let reachability = WifiReachability::classify(values);
        if reachability != WifiReachability::Unknown {
            return reachability;
        }

        // The closing witness can prove that a family is not configured,
        // rather than merely missing a connectivity reading for it. Accept
        // explicit NONE from the one configured, usable family if the absent
        // family has no contradictory connectivity or default route.
        let (configured, absent, absent_is_default) = match (&self.ip4, &self.ip6) {
            (Some(_), None) => (0, 1, self.default6),
            (None, Some(_)) => (1, 0, self.default4),
            _ => return reachability,
        };
        if usable[configured]
            && values[configured] == Some(1)
            && !absent_is_default
            && matches!(self.connectivity[absent], None | Some(0 | 1))
        {
            WifiReachability::NoInternet
        } else {
            reachability
        }
    }

    /// NM can update a lease inside the same IP config object. The exact
    /// closing activation's payload must still match the published route.
    pub(super) fn same_lease_payload(
        &self,
        group: &ScopedWifiReadback,
        detail: WifiConnectionDetail,
        ipv6: WifiIpv6Readback,
    ) -> bool {
        // Apply exactly the same family/default gating as publication.
        // A renamed saved profile is not a lease change.
        let closing = self.finish(detail, ipv6, HttpProxyState::Unknown, None);
        let old = &group.network.detail;
        let current = &closing.network.detail;
        old.ip4_address == current.ip4_address
            && old.gateway == current.gateway
            && old.dns == current.dns
            && (!old.dns.is_empty() || old.dns_report_complete == current.dns_report_complete)
            && group.ipv6 == closing.ipv6
    }

    pub(super) fn finish(
        &self,
        mut detail: WifiConnectionDetail,
        mut ipv6: WifiIpv6Readback,
        proxy: HttpProxyState,
        ap: Option<WifiBroadcast>,
    ) -> ScopedWifiReadback {
        // GENERAL.CONNECTION is a saved-profile alias, never a broadcast name.
        detail.ssid.clear();
        detail.directional_link_rates = None;
        if self.ip4.is_none() {
            detail.ip4_address.clear();
        }
        if self.ip4.is_none() || !self.default4 {
            detail.gateway.clear();
        }
        if self.ip6.is_none() {
            ipv6.address = None;
        }
        if self.ip6.is_none() || !self.default6 {
            ipv6.gateway = None;
        }
        let configured = [self.ip4.is_some(), self.ip6.is_some()];
        // Empty DNS is informative only for a complete, identified lease.
        // An otherwise partial family remains unknown rather than proving
        // that the connection reported no resolvers.
        detail.dns_report_complete &= self.ap.is_some()
            && configured.into_iter().any(|present| present)
            && (!configured[0] || ipv4_host_rank(&detail.ip4_address).is_some())
            && (!configured[1] || ipv6.address.is_some());
        // An out-of-scope resolver cannot be shown and must not turn
        // into positive proof of an empty list after family filtering.
        detail.dns_report_complete &= detail.dns.iter()
            .all(|server| configured[server.contains(':') as usize]);
        bound_scoped_dns(&mut detail.dns, configured);
        ScopedWifiReadback {
            network: WifiNetworkDetails { detail, proxy },
            ap: self.ap.as_ref().and(ap),
            ipv6,
            link_rate_kbps: None,
            reachability: WifiReachability::Unknown,
        }
    }
}

// Keep the actual identity inside the worker; UI never receives device object
// paths, active profile UUIDs, proxy URLs, PAC contents or credentials.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WifiLinkIdentity {
    pub(super) device: String,
    pub(super) device_path: String,
    pub(super) activation_path: String,
}

#[cfg(test)]
pub(crate) fn bracketed_wifi_dns_fixture(
    opening_dns: &str, closing_dns: &str, connectivity: u8,
) -> Option<ScopedWifiReadback> {
    // Use the production parser, AP/config witness, lease equality and
    // reachability classification. No command/probe or network dependency.
    const LEASE: &str = concat!(
        "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
        "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/7\n",
        "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/2\n",
        "IP4.ADDRESS[1]:192.0.2.27/24\nIP4.GATEWAY:192.0.2.1\n",
        "IP6.ADDRESS[1]:2001:db8::1/64\n",
    );
    let witness = WifiRouteWitness {
        ap: Some("/org/freedesktop/NetworkManager/AccessPoint/5".to_owned()),
        ip4: Some("/org/freedesktop/NetworkManager/IP4Config/8".to_owned()),
        ip6: Some("/org/freedesktop/NetworkManager/IP6Config/9".to_owned()),
        default4: true,
        default6: false,
        connectivity: [Some(connectivity), Some(connectivity)],
    };
    let (owner, detail, ipv6) = scoped_wifi_lease(&format!("{LEASE}{opening_dns}"))?;
    let (closing_owner, closing_detail, closing_ipv6) = scoped_wifi_lease(&format!("{LEASE}{closing_dns}"))?;
    if owner != closing_owner { return None; }
    let mut group = witness.finish(detail, ipv6, HttpProxyState::Unknown,
        Some(WifiBroadcast { ssid: "synthetic-same-ssid".into(), signal: Some(65) }));
    group.reachability = witness.stable_reachability(&witness, &group.network.detail, &group.ipv6);
    witness.same_lease_payload(&group, closing_detail, closing_ipv6).then_some(group)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn nm_object_path(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|id| {
        !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn active_wifi_identity(raw: &str) -> Option<WifiLinkIdentity> {
    // Use the same latest-record and uniqueness rules as route readback. The
    // post-read bracket must not authenticate a retired record from this read.
    scoped_wifi_lease(raw).map(|(identity, _, _)| identity)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn scoped_wifi_lease(
    raw: &str,
) -> Option<(WifiLinkIdentity, WifiConnectionDetail, WifiIpv6Readback)> {
    let mut sample = select_nmcli_wifi(raw).ok()?;
    if sample.identity_changed
        || sample.duplicate_device
        || sample.competing_transition
        || !nm_object_path(&sample.device_path, "/org/freedesktop/NetworkManager/Devices/")
        || !nm_object_path(
            &sample.activation_path,
            "/org/freedesktop/NetworkManager/ActiveConnection/",
        )
    {
        return None;
    }
    let identity = WifiLinkIdentity {
        device: sample.detail.device.clone(),
        device_path: sample.device_path,
        activation_path: sample.activation_path,
    };
    // A malformed family is not a proved empty resolver list. Keep usable
    // literals from the other family and never classify a lookup from this.
    let invalid = sample.dns_invalid;
    sample.detail.dns.retain(|value| !invalid[value.contains(':') as usize]);
    sample.detail.dns_report_complete = !sample.dns_foreign_zone && !invalid.into_iter().any(|bad| bad);
    Some((identity, sample.detail, sample.ipv6))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn decode_nm_object<'a>(raw: &'a str, prefix: &str) -> Option<Option<&'a str>> {
    let path = raw.trim().strip_prefix("o \"")?.strip_suffix('"')?;
    if path == "/" {
        Some(None)
    } else {
        nm_object_path(path, prefix).then_some(Some(path))
    }
}

/// The owner-bound AccessPoint.HwAddress D-Bus property. Kept on the
/// worker only; not candidate selection by display name or scanned data.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn nm_station_peer(raw: &str) -> Option<&str> {
    let value = raw.trim().strip_prefix("s \"")?.strip_suffix('"')?;
    default_network_details::station_peer(value)
}

/// NetworkManager exposes Device.Wireless.Bitrate (kbit/s) and
/// Device.Wired.Speed (Mbit/s) as D-Bus uint32. Do not infer a rate from
/// signal strength, AP capabilities, bytes transferred or a value of zero.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn decode_nm_link_rate(raw: &str, wired: bool) -> Option<u64> {
    let mut parts = raw.split_ascii_whitespace();
    if parts.next()? != "u" { return None; }
    let digits = parts.next()?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) || parts.next().is_some() {
        return None;
    }
    let value = digits.parse::<u32>().ok()?;
    // NetworkManager uses zero for unknown. Also reject the unsigned
    // all-ones sentinel, never presenting a nonsensical claimed speed.
    if value == 0 || value == u32::MAX { return None; }
    Some(u64::from(value) * if wired { 1_000 } else { 1 })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn decode_nm_bool(raw: &str) -> Option<bool> {
    match raw.trim() {
        "b true" => Some(true),
        "b false" => Some(false),
        _ => None,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn decode_wifi_broadcast(ssid: &str, strength: Option<&str>) -> Option<WifiBroadcast> {
    let mut octets = ssid.split_ascii_whitespace();
    if octets.next()? != "ay" {
        return None;
    }
    let len = octets.next()?.parse::<usize>().ok()?;
    if !(1..=32).contains(&len) {
        return None;
    }
    let bytes: Vec<u8> = (0..len)
        .map(|_| octets.next()?.parse::<u8>().ok())
        .collect::<Option<_>>()?;
    if octets.next().is_some() {
        return None;
    }
    let ssid = String::from_utf8(bytes).ok()?;
    if ssid.trim().is_empty() || validate_wifi_ssid(&ssid).is_err() {
        return None;
    }
    let signal = strength
        .and_then(|value| value.trim().strip_prefix("y "))
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|&value| value <= 100);
    Some(WifiBroadcast { ssid, signal })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn decode_busctl_string(raw: &str) -> Option<&str> {
    let value = raw.trim().strip_prefix("s \"")?.strip_suffix('"')?;
    (!value.is_empty() && !value.chars().any(|ch| matches!(ch, '"' | '\\') || ch.is_control()))
        .then_some(value)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn is_nm_bus_owner(value: &str) -> bool {
    let Some((major, minor)) = value.strip_prefix(':').and_then(|s| s.split_once('.')) else {
        return false;
    };
    [major, minor].into_iter().all(|part| {
        !part.is_empty() && part.len() <= 20 && part.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn nm_http_proxy_mode(raw: &str) -> HttpProxyState {
    match raw.trim() {
        "0" | "none" | "0 (none)" => HttpProxyState::NotConfigured,
        "1" | "auto" | "1 (auto)" => HttpProxyState::Automatic,
        _ => HttpProxyState::Unknown,
    }
}

/// Validate the canonical 8-4-4-4-12 NetworkManager connection UUID.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn is_valid_nmcli_uuid(uuid: &str) -> bool {
    uuid.len() == 36 && uuid.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

/// Validate a Wi-Fi SSID (non-empty, `<= 32` bytes, zero NUL/CR/LF/control chars).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn validate_wifi_ssid(ssid: &str) -> Result<&str, &'static str> {
    if ssid.is_empty() {
        return Err("SSID must not be empty");
    }
    if ssid.len() > MAX_WIFI_SSID_BYTES {
        return Err("SSID exceeds 32 bytes");
    }
    if ssid.chars().any(char::is_control) {
        return Err("SSID contains control characters");
    }
    Ok(ssid)
}

/// Validate a WPA2/WPA3 passphrase or PSK (8..=64 bytes, zero NUL/CR/LF/control chars).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn validate_wifi_psk(psk: &str) -> Result<&str, &'static str> {
    if psk.len() < MIN_WIFI_PSK_BYTES || psk.len() > MAX_WIFI_PSK_BYTES {
        return Err("Password must be 8 to 64 characters");
    }
    if psk.chars().any(char::is_control) {
        return Err("Password contains disallowed control characters");
    }
    Ok(psk)
}

/// Validate an interface name for native commands or scoped read-only display.
pub(crate) fn is_valid_net_device(device: &str) -> bool {
    !device.is_empty()
        && device.len() <= 32
        && !device.starts_with('-')
        && device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// An independently observed default for this address family can disprove
/// a cached gateway's current default ownership. A positively verified
/// absence retires any default gateway for that family, even without an
/// owner name; missing/invalid evidence does not retire a valid cache.
pub(crate) fn default_route_conflicts(owner: Option<&str>, observed: (Option<&str>, bool)) -> bool {
    if observed == (None, true) { return true; }
    owner.filter(|name| is_valid_net_device(name))
        .zip(observed.0.filter(|name| is_valid_net_device(name)))
        .is_some_and(|(owner, observed)| owner != observed)
}

/// Format an ephemeral `nmcli` `passwd-file` payload (`802-11-wireless-security.psk:<psk>\n`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn format_nmcli_passwd_file(psk: &str) -> Result<String, &'static str> {
    let clean = validate_wifi_psk(psk)?;
    Ok(format!("802-11-wireless-security.psk:{clean}\n"))
}

/// Redact any occurrence of a Wi-Fi secret before logging or surfacing diagnostics.
#[cfg(test)]
pub(crate) fn redact_wifi_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}

/// Split a single `nmcli -t` colon-delimited line while unescaping `\:` and `\\`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn unescape_nmcli_terse_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                cur.push(next);
            } else {
                cur.push('\\');
            }
        } else if ch == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

/// Parse `nmcli -t -f NAME,UUID,TYPE,ACTIVE connection show` for saved Wi-Fi profiles.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn parse_nmcli_saved_wifi(raw: &str) -> Vec<SavedWifiNetwork> {
    let mut saved = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let fields = unescape_nmcli_terse_fields(line);
        if fields.len() < 4 {
            continue;
        }
        let name = fields[0].as_str();
        let uuid = fields[1].trim();
        let conn_type = fields[2].trim();
        let active = fields[3].trim().eq_ignore_ascii_case("yes");
        if !matches!(conn_type, "802-11-wireless" | "wifi") {
            continue;
        }
        if name.is_empty()
            || name.bytes().any(|b| b < 0x20 || b == 0x7f)
            || !is_valid_nmcli_uuid(uuid)
        {
            continue;
        }
        saved.push(SavedWifiNetwork {
            name: name.to_owned(),
            uuid: uuid.to_owned(),
            active,
        });
    }
    saved.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.name.cmp(&b.name)));
    saved
}

/// Parse `nmcli -t -f IN-USE,SSID,BSSID,SIGNAL,FREQ,SECURITY dev wifi list`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn parse_nmcli_wifi_scan(raw: &str, saved: &[SavedWifiNetwork]) -> Vec<WifiNetwork> {
    let mut by_ssid: std::collections::BTreeMap<String, WifiNetwork> =
        std::collections::BTreeMap::new();
    for line in raw.lines() {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let fields = unescape_nmcli_terse_fields(line);
        if fields.len() < 6 {
            continue;
        }
        let in_use = fields[0].trim() == "*";
        let ssid = fields[1].as_str();
        if ssid.trim().is_empty() || validate_wifi_ssid(ssid).is_err() {
            continue;
        }
        let bssid = fields[2].trim().to_owned();
        let signal = fields[3]
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|sample| *sample <= 100);
        let band = WifiBand::from_freq_str(&fields[4]);
        let security = WifiSecurity::parse(&fields[5]);
        let saved_entry = saved.iter().find(|s| s.name == ssid);
        let candidate = WifiNetwork {
            ssid: ssid.to_owned(),
            bssid,
            signal,
            band,
            security,
            in_use,
            saved: saved_entry.is_some(),
            saved_uuid: saved_entry.map(|s| s.uuid.clone()),
        };
        match by_ssid.get(ssid) {
            Some(prev) if prev.in_use && !candidate.in_use => {}
            Some(prev) if prev.in_use == candidate.in_use && prev.signal >= candidate.signal => {}
            _ => {
                by_ssid.insert(ssid.to_owned(), candidate);
            }
        }
    }
    let mut out: Vec<WifiNetwork> = by_ssid.into_values().collect();
    out.sort_by(|a, b| {
        b.in_use
            .cmp(&a.in_use)
            .then_with(|| b.saved.cmp(&a.saved))
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    out
}

/// Positive, read-only Ethernet projection. An activated link is not proof
/// of Internet access, and no Wi-Fi or Steam account status feeds this type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EthernetStatus {
    Connected,
    NoInternet,
    Disconnected,
    Connecting,
    Unknown,
}

/// Selected-port, same-generation Ethernet Internet reachability readback.
/// Separate from the physical link status (`EthernetStatus`) and never
/// inferred from Wi-Fi, Steam login, or another port's lease.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum EthernetReachability {
    #[default]
    Unknown,
    NoInternet,
    Portal,
    Limited,
    Full,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct EthernetRoutes {
    /// The interface of the selected, witnessed Ethernet route group.
    pub(crate) device: Option<String>,
    pub(crate) ipv4: String,
    pub(crate) gateway4: String,
    pub(crate) ipv6: Option<(std::net::Ipv6Addr, u8)>,
    pub(crate) gateway6: Option<std::net::Ipv6Addr>,
    pub(crate) dns: Vec<String>,
    /// True only for a complete, selected same-port resolver observation.
    pub(crate) dns_report_complete: bool,
    /// Negotiated wired speed in decimal kbit/s; travels with this port's routes.
    pub(crate) link_rate_kbps: Option<u64>,
    /// Same-port, same-generation Internet reachability; travels with this port's routes.
    pub(crate) reachability: EthernetReachability,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EthernetReadback {
    pub(crate) status: EthernetStatus,
    pub(crate) routes: Option<EthernetRoutes>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct EthernetSample {
    pub(in crate::bigpicture) device: String,
    pub(in crate::bigpicture) device_path: String,
    pub(in crate::bigpicture) activation: Option<String>,
    pub(in crate::bigpicture) state: u32,
    pub(in crate::bigpicture) routes: EthernetRoutes,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct EthernetWitness {
    pub(in crate::bigpicture) carrier: bool,
    pub(in crate::bigpicture) ip4: Option<String>,
    pub(in crate::bigpicture) ip6: Option<String>,
    pub(in crate::bigpicture) default4: bool,
    pub(in crate::bigpicture) default6: bool,
    pub(in crate::bigpicture) connectivity: [u32; 2],
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn ethernet_samples(raw: &str) -> Option<Vec<EthernetSample>> {
    let mut wired = Vec::new();
    let mut paths = std::collections::BTreeSet::new();
    for sample in nmcli_device_samples(raw).into_values().filter(|row| row.is_ethernet()) {
        // A duplicate/malformed record cannot authenticate a known port.
        if wired.len() == 4 || sample.duplicate_device || sample.identity_changed
            || !nm_object_path(&sample.device_path, "/org/freedesktop/NetworkManager/Devices/")
            || !paths.insert(sample.device_path.clone())
        {
            return None;
        }
        let activation = match sample.activation_path.as_str() {
            "" | "/" | "--" => None,
            path if nm_object_path(path, "/org/freedesktop/NetworkManager/ActiveConnection/") => {
                Some(path.to_owned())
            }
            _ => return None,
        };
        // A malformed family is not proved empty. Do not leak surviving
        // literals from that family; keep independently valid other-family DNS.
        let invalid = sample.dns_invalid;
        let mut dns = sample.detail.dns;
        dns.retain(|value| !invalid[value.contains(':') as usize]);
        wired.push(EthernetSample {
            device: sample.detail.device,
            device_path: sample.device_path,
            activation,
            state: sample.state?,
            routes: EthernetRoutes {
                device: None,
                ipv4: sample.detail.ip4_address,
                gateway4: sample.detail.gateway,
                ipv6: sample.ipv6.address,
                gateway6: sample.ipv6.gateway,
                dns,
                dns_report_complete: !sample.dns_foreign_zone && !invalid.into_iter().any(|bad| bad),
                link_rate_kbps: None,
                reachability: EthernetReachability::Unknown,
            },
        });
    }
    (!wired.is_empty()).then_some(wired)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn classify_ethernet_reachability(
    witness: &EthernetWitness,
    v4: Option<u8>,
    v6: Option<u8>,
    single_family_no_internet: bool,
) -> EthernetReachability {
    let usable = [witness.ip4.is_some() && v4.is_some(), witness.ip6.is_some() && v6.is_some()];
    let mut values = witness.connectivity.map(|code| (1..=4).contains(&code).then_some(code as u8));
    // Require a usable address on the same address family before accepting
    // Portal/Limited/Full. Never borrow the other family's address.
    for (value, present) in values.iter_mut().zip(usable) {
        if !present && matches!(*value, Some(2..=4)) {
            *value = None;
        }
    }
    // Link-local IPv4 or link-local/ULA-only IPv6 are valid local addresses,
    // not independent proof of Full Internet reachability.
    if values[0] == Some(4) && v4 != Some(1) {
        values[0] = None;
    }
    if values[1] == Some(4) && v6 != Some(2) {
        values[1] = None;
    }
    if values.contains(&Some(4)) {
        EthernetReachability::Full
    } else if values == [Some(1), Some(1)] || single_family_no_internet {
        EthernetReachability::NoInternet
    } else if values.contains(&Some(2)) {
        EthernetReachability::Portal
    } else if values.contains(&Some(3)) {
        EthernetReachability::Limited
    } else {
        EthernetReachability::Unknown
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn project_ethernet(
    samples: Vec<EthernetSample>, witnesses: Vec<EthernetWitness>,
) -> Option<EthernetReadback> {
    use EthernetStatus::*;
    if samples.is_empty() || samples.len() != witnesses.len() {
        return None;
    }
    let mut links = Vec::new();
    let mut routes = Vec::new();
    for (sample, witness) in samples.into_iter().zip(witnesses) {
        let status = match (sample.state, witness.carrier, sample.activation.as_ref()) {
            // Carrier down revokes an old activation even before NM changes State.
            (_, false, _) | (30, _, None) => Disconnected,
            (100, true, Some(_)) => {
                let mut scoped = sample.routes;
                // Carry the same carrier/activation-witnessed interface with
                // the candidate. Only the selected route group can expose it.
                scoped.device = Some(sample.device);
                if witness.ip4.is_none() {
                    scoped.ipv4.clear();
                }
                if !witness.default4 || witness.ip4.is_none() {
                    scoped.gateway4.clear();
                }
                if witness.ip6.is_none() {
                    scoped.ipv6 = None;
                }
                if !witness.default6 || witness.ip6.is_none() {
                    scoped.gateway6 = None;
                }
                let configured = [witness.ip4.is_some(), witness.ip6.is_some()];
                // As on Wi-Fi, an absent/unusable configuration or a
                // resolver outside the witnessed family cannot prove emptiness.
                scoped.dns_report_complete &= configured.into_iter().any(|present| present)
                    && (!configured[0] || ipv4_host_rank(&scoped.ipv4).is_some())
                    && (!configured[1] || scoped.ipv6.is_some_and(|(_, bits)| bits <= 128))
                    && scoped.dns.iter().all(|server| configured[server.contains(':') as usize]);
                bound_scoped_dns(&mut scoped.dns, configured);
                // Keep the route claim separate from the address/config payload.
                // A competing default with incomplete IP data still prevents
                // choosing the wrong port as the sole default.
                let claims_default = witness.default4 || witness.default6;
                let has_default_config = (witness.default4 && witness.ip4.is_some())
                    || (witness.default6 && witness.ip6.is_some());
                let v4 = ipv4_host_rank(&scoped.ipv4);
                let v6 = scoped.ipv6
                    .filter(|&(_, bits)| bits <= 128)
                    .and_then(|(ip, _)| ipv6_scope_rank(ip));
                let has_usable_v4 = witness.ip4.is_some() && v4.is_some();
                let has_usable_v6 = witness.ip6.is_some() && v6.is_some();
                let single_family_no_internet = match (&witness.ip4, &witness.ip6) {
                    (Some(_), None) => has_usable_v4
                        && witness.connectivity[0] == 1
                        && !witness.default6
                        && matches!(witness.connectivity[1], 0 | 1),
                    (None, Some(_)) => has_usable_v6
                        && witness.connectivity[1] == 1
                        && !witness.default4
                        && matches!(witness.connectivity[0], 0 | 1),
                    _ => false,
                };
                scoped.reachability = classify_ethernet_reachability(
                    &witness, v4, v6, single_family_no_internet,
                );
                routes.push((scoped, claims_default, has_default_config));
                if witness.connectivity == [1, 1] || single_family_no_internet {
                    NoInternet
                } else {
                    Connected
                }
            }
            (40..=99, true, _) => Connecting,
            _ => Unknown,
        };
        links.push(status);
    }
    let status = if links.contains(&Connected) {
        Connected
    } else if links.contains(&NoInternet) {
        // A second transitioning/unverified link rules out aggregate NoInternet.
        if links.iter().all(|link| matches!(link, NoInternet | Disconnected)) {
            NoInternet
        } else {
            Connected
        }
    } else if links.contains(&Connecting) {
        Connecting
    } else if links.iter().all(|link| *link == Disconnected) {
        Disconnected
    } else {
        Unknown
    };
    let routes = if routes.len() == 1 {
        // The Ethernet section also shows one local-only link, without
        // suggesting a default gateway when that family lacks a witness.
        routes.pop().map(|(routes, _, _)| routes)
    } else {
        // Other active ports (e.g. a local LAN) must not hide one verified
        // default port. Split-family or competing defaults cannot identify a
        // single port. Never combine addresses/DNS from different leases.
        let mut defaults = routes.into_iter().filter(|(_, claims, _)| *claims);
        match (defaults.next(), defaults.next()) {
            (Some((routes, _, true)), None) => Some(routes),
            _ => None,
        }
    };
    Some(EthernetReadback { status, routes })
}

#[cfg(test)]
mod w49_ethernet_projection_tests {
    use super::*;

    const WIFI: &str = concat!(
        "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100 (connected)\n",
        "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/4\n",
        "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
        "GENERAL.CONNECTION:wireless-only\nIP4.ADDRESS[1]:203.0.113.3/24\n",
        "IP4.GATEWAY:203.0.113.1\nIP4.DNS[1]:203.0.113.53\n",
    );
    const WIRED: &str = concat!(
        "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
        "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/5\n",
        "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/8\n",
        "IP4.ADDRESS[1]:192.0.2.10/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n",
        "IP6.ADDRESS[1]:2001:db8::2/64\nIP6.GATEWAY:fe80::1\nIP6.DNS[1]:2001:db8::53\n",
    );

    fn witness(carrier: bool, connectivity: [u32; 2]) -> EthernetWitness {
        EthernetWitness {
            carrier,
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()),
            default4: true,
            default6: false,
            connectivity,
        }
    }

    #[test]
    fn w53_default_absence_and_wired_dns_are_independent_family_proofs() {
        assert!(default_route_conflicts(Some("eth-fixture"), (None, true)));
        assert!(default_route_conflicts(None, (None, true)));
        assert!(!default_route_conflicts(Some("eth-fixture"), (None, false)));
        assert!(!default_route_conflicts(Some("eth-fixture"), (Some("invalid%iface"), false)));
        assert!(default_route_conflicts(Some("eth-fixture"), (Some("wlan-fixture"), false)));

        let empty = WIRED.replace("IP4.DNS[1]:192.0.2.53\n", "")
            .replace("IP6.DNS[1]:2001:db8::53\n", "");
        let empty = ethernet_samples(&empty).unwrap();
        let good = witness(true, [4, 1]);
        let routes = project_ethernet(empty.clone(), vec![good.clone()]).unwrap().routes.unwrap();
        assert!(routes.dns.is_empty() && routes.dns_report_complete);
        let broken4 = format!("{WIRED}IP4.DNS[2]:not-a-resolver\n");
        let broken6 = format!("{WIRED}IP6.DNS[2]:not-a-resolver\n");
        let both_bad = format!("{WIRED}IP4.DNS[2]:not-a-resolver\nIP6.DNS[2]:not-a-resolver\n");
        for (raw, expected) in [(broken4, vec!["2001:db8::53"]), (broken6, vec!["192.0.2.53"]),
            (both_bad, Vec::<&str>::new())] {
            let routes = project_ethernet(ethernet_samples(&raw).unwrap(), vec![good.clone()])
                .unwrap().routes.unwrap();
            assert_eq!(routes.dns.iter().map(String::as_str).collect::<Vec<_>>(), expected);
            assert!(!routes.dns_report_complete);
        }
        let mut no_v4 = good.clone();
        no_v4.ip4 = None;
        let routes = project_ethernet(ethernet_samples(WIRED).unwrap(), vec![no_v4.clone()])
            .unwrap().routes.unwrap();
        assert_eq!(routes.dns, ["2001:db8::53"]);
        assert!(!routes.dns_report_complete, "out-of-scope DNS cannot prove emptiness");
        no_v4.ip6 = None;
        let routes = project_ethernet(empty.clone(), vec![no_v4]).unwrap().routes.unwrap();
        assert!(routes.dns.is_empty() && !routes.dns_report_complete);
        let other = WIRED.replace("eth-fixture", "usb-fixture")
            .replace("Devices/5", "Devices/6").replace("ActiveConnection/8", "ActiveConnection/9");
        let ambiguous = project_ethernet(ethernet_samples(&format!("{WIRED}{other}")).unwrap(),
            vec![good.clone(), good.clone()]).unwrap();
        assert!(ambiguous.routes.is_none(), "competing ports cannot supply a resolver list");
        assert!(project_ethernet(empty, vec![witness(false, [4, 4])]).unwrap().routes.is_none());
    }

    #[test]
    fn w49_ethernet_wired_and_wifi_use_distinct_same_port_leases() {
        assert!(ethernet_samples(WIFI).is_none());
        let both = format!("{WIFI}{WIRED}");
        let sample = ethernet_samples(&both).unwrap();
        assert_eq!(sample.len(), 1);
        assert_eq!(sample[0].device, "eth-fixture");
        let mut proof = witness(true, [4, 1]);
        let online = project_ethernet(sample.clone(), vec![proof.clone()]).unwrap();
        assert_eq!(online.status, EthernetStatus::Connected);
        let route = online.routes.unwrap();
        assert_eq!(route.device.as_deref(), Some("eth-fixture"));
        assert_eq!(route.ipv4, "192.0.2.10/24");
        assert_eq!(route.gateway4, "192.0.2.1");
        assert_eq!(route.ipv6.unwrap().0.to_string(), "2001:db8::2");
        assert_eq!(route.gateway6, None);
        assert_eq!(route.dns, ["192.0.2.53", "2001:db8::53"]);
        assert_eq!(parse_nmcli_device_detail(&both).unwrap().gateway, "203.0.113.1");
        proof.connectivity = [1, 1];
        proof.ip4 = None;
        let local = project_ethernet(sample.clone(), vec![proof]).unwrap();
        assert_eq!(local.status, EthernetStatus::NoInternet);
        let route = local.routes.unwrap();
        assert!(route.ipv4.is_empty() && route.gateway4.is_empty());
        assert_eq!(route.dns, ["2001:db8::53"]);
        // Positive link loss cannot carry the previous route back even if
        // NetworkManager has not yet retired the active connection object.
        let unplugged = project_ethernet(sample, vec![witness(false, [4, 4])]).unwrap();
        assert_eq!(unplugged.status, EthernetStatus::Disconnected);
        assert!(unplugged.routes.is_none());
    }

    fn multihomed_samples() -> Vec<EthernetSample> {
        let usb = WIRED
            .replace("eth-fixture", "usb-fixture")
            .replace("Devices/5", "Devices/6")
            .replace("ActiveConnection/8", "ActiveConnection/12")
            .replace("192.0.2.", "198.51.100.")
            .replace("2001:db8::", "2001:db8:1::")
            .replace("fe80::1", "fe80::2");
        ethernet_samples(&format!("{WIFI}{WIRED}{usb}")).unwrap()
    }

    #[test]
    fn w52_dualstack_dns_budgets_follow_current_same_interface_config() {
        let mut resolvers = String::new();
        for i in 1..=9 {
            resolvers.push_str(&format!("IP4.DNS[{i}]:192.0.2.{i}\n"));
        }
        resolvers.push_str("IP6.DNS[1]:fe80::53%eth-fixture\nIP6.DNS[2]:fe80::99%vpn-fixture\n");
        let base = WIRED.split("IP4.DNS[1]").next().unwrap();
        let raw_wired = format!("{base}{resolvers}");
        let raw_wifi = raw_wired.replace("GENERAL.TYPE:ethernet", "GENERAL.TYPE:wifi");
        let vpn = "GENERAL.DEVICE:vpn-fixture\nGENERAL.TYPE:tun\nGENERAL.STATE:100\nIP6.DNS[1]:2001:db8::99\n";
        let wired = ethernet_samples(&format!("{vpn}{raw_wired}")).unwrap();
        let (_, wifi, ipv6) = scoped_wifi_lease(&format!("{vpn}{raw_wifi}")).unwrap();
        assert_eq!(wifi.dns.len(), 9);
        assert_eq!(parse_nmcli_device_detail(&raw_wifi).unwrap().dns.last().unwrap(), "fe80::53");
        for ip4 in [false, true] {
            for ip6 in [false, true] {
                let mut eth_proof = witness(true, [4, 4]);
                if !ip4 { eth_proof.ip4 = None; }
                if !ip6 { eth_proof.ip6 = None; }
                let wifi_proof = WifiRouteWitness {
                    ap: None, ip4: eth_proof.ip4.clone(), ip6: eth_proof.ip6.clone(),
                    default4: ip4, default6: ip6, connectivity: [None; 2],
                };
                let wired = project_ethernet(wired.clone(), vec![eth_proof]).unwrap().routes.unwrap();
                let wireless = wifi_proof.finish(wifi.clone(), ipv6.clone(), HttpProxyState::Unknown, None);
                let dns = &wireless.network.detail.dns;
                assert_eq!(&wired.dns, dns);
                assert_eq!(dns.len(), if ip4 { 8 } else { usize::from(ip6) });
                assert_eq!(dns.last().is_some_and(|ip| ip == "fe80::53"), ip6);
                assert!(dns.iter().all(|ip| ip.starts_with("192.0.2.") || ip == "fe80::53"));
                if ip4 && ip6 {
                    assert_eq!(&dns[..7], &(1..=7).map(|i| format!("192.0.2.{i}")).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn m35a_foreign_dns_zone_is_not_a_broken_local_family_or_a_proof_of_empty() {
        let base = WIRED.lines().filter(|line| !line.starts_with("IP6.DNS"))
            .collect::<Vec<_>>().join("\n");
        for (lines, expected, complete) in [
            ("IP6.DNS[1]:fe80::53%eth-fixture", Some("fe80::53"), true),
            ("IP6.DNS[1]:fe80::53%usb-fixture", None, false),
            ("IP6.DNS[1]:fe80::53%usb-fixture\nIP6.DNS[2]:fe80::53%eth-fixture", Some("fe80::53"), false),
            ("IP6.DNS[1]:fe80::53%eth-fixture\nIP6.DNS[2]:fe80::53%usb-fixture", Some("fe80::53"), false),
            ("IP6.DNS[1]:fe80::53%eth-fixture\nIP6.DNS[2]:2001:db8::53%usb-fixture", None, false),
            ("IP6.DNS[1]:fe80::53%eth-fixture\nIP6.DNS[bad]:fe80::53%usb-fixture", None, false),
        ] {
            let raw = format!("{base}\n{lines}\n");
            let mut wanted = vec!["192.0.2.53"];
            wanted.extend(expected);
            let routes = project_ethernet(ethernet_samples(&raw).unwrap(), vec![witness(true, [4, 4])])
                .unwrap().routes.unwrap();
            assert_eq!(routes.dns, wanted, "{lines}");
            assert_eq!(routes.dns_report_complete, complete, "{lines}");
            let (_, wifi, _) = scoped_wifi_lease(&raw.replace("GENERAL.TYPE:ethernet", "GENERAL.TYPE:wifi")).unwrap();
            assert_eq!(wifi.dns, wanted, "{lines}");
            assert_eq!(wifi.dns_report_complete, complete, "{lines}");
        }
    }

    #[test]
    fn w52_ethernet_scope_follows_the_selected_lease_even_with_identical_link_local_ips() {
        let eth_record = WIRED.replace("2001:db8::2/64", "fe80::17%eth-fixture/64")
            .replace("IP6.GATEWAY:fe80::1", "IP6.GATEWAY:fe80::1%eth-fixture")
            .replace("IP6.DNS[1]:2001:db8::53",
                "IP6.DNS[1]:fe80::53%eth-fixture\nIP6.DNS[2]:2001:db8::53");
        let usb_record = eth_record.replace("eth-fixture", "usb-fixture")
            .replace("Devices/5", "Devices/6")
            .replace("ActiveConnection/8", "ActiveConnection/12");
        // The same numeric address, gateway and DNS also exist on Wi-Fi.
        // An explicitly wrong zone in the USB DNS record must be discarded.
        let raw = format!("{WIFI}IP6.ADDRESS[1]:fe80::17/64\nIP6.GATEWAY:fe80::1\n\
            IP6.DNS[1]:fe80::53\n{usb_record}IP6.DNS[3]:fe80::99%wlan-fixture\n{eth_record}");
        let samples = ethernet_samples(&raw).unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].device, "eth-fixture");
        assert_eq!(samples[1].device, "usb-fixture");
        assert!(samples.iter().all(|sample| sample.routes.device.is_none()));

        let mut eth = witness(true, [4, 4]);
        eth.default6 = true;
        let mut usb = witness(true, [4, 4]);
        usb.default4 = false;
        usb.ip4 = Some("/org/freedesktop/NetworkManager/IP4Config/11".into());
        usb.ip6 = Some("/org/freedesktop/NetworkManager/IP6Config/21".into());
        let project = |eth, usb| project_ethernet(samples.clone(), vec![eth, usb]).unwrap();
        let assert_local = |routes: EthernetRoutes, expected_device| {
            assert_eq!(routes.device.as_deref(), Some(expected_device));
            assert_eq!(routes.ipv6, Some(("fe80::17".parse().unwrap(), 64)));
            assert_eq!(routes.gateway6, Some("fe80::1".parse().unwrap()));
            assert_eq!(routes.dns, ["192.0.2.53", "fe80::53", "2001:db8::53"]);
        };
        assert_local(project(eth.clone(), usb.clone()).routes.unwrap(), "eth-fixture");

        usb.default6 = true;
        assert!(project(eth.clone(), usb.clone()).routes.is_none());
        eth.default6 = false;
        // Two different IPv4/IPv6 default owners are still ambiguous.
        assert!(project(eth.clone(), usb.clone()).routes.is_none());
        eth.default4 = false;
        assert_local(project(eth.clone(), usb.clone()).routes.unwrap(), "usb-fixture");

        usb.ip6 = None;
        assert!(project(eth.clone(), usb).routes.is_none());
        let retired = witness(false, [4, 4]);
        let local_only = project(eth, retired).routes.unwrap();
        assert_eq!(local_only.device.as_deref(), Some("eth-fixture"));
        assert_eq!(local_only.gateway6, None);
    }

    #[test]
    fn w52_nm_rate_units_and_unknown_are_not_signal_or_throughput() {
        assert_eq!(decode_nm_link_rate("u 866700\n", false), Some(866_700));
        assert_eq!(decode_nm_link_rate("u 1000", true), Some(1_000_000));
        for malformed in ["", "u 0", "u 4294967295", "u 4294967296", "u -1",
                          "u +12", "y 75", "s 1000", "u 1000 u 100", "u 1.5"] {
            assert_eq!(decode_nm_link_rate(malformed, false), None, "{malformed}");
            assert_eq!(decode_nm_link_rate(malformed, true), None, "{malformed}");
        }
    }

    #[test]
    fn w52_ethernet_rate_follows_only_the_selected_port_and_never_the_other_link() {
        let mut samples = multihomed_samples();
        samples[0].routes.link_rate_kbps = Some(1_000_000);
        samples[1].routes.link_rate_kbps = Some(2_500_000);
        let mut eth = witness(true, [4, 4]);
        let mut usb = witness(true, [4, 4]);
        usb.default4 = false;
        let chosen = |ports: Vec<EthernetSample>, eth, usb| {
            project_ethernet(ports, vec![eth, usb]).unwrap().routes
                .and_then(|route| route.link_rate_kbps)
        };
        assert_eq!(chosen(samples.clone(), eth.clone(), usb.clone()), Some(1_000_000));
        usb.default6 = true;
        assert_eq!(chosen(samples.clone(), eth.clone(), usb.clone()), None);
        eth.default4 = false;
        assert_eq!(chosen(samples.clone(), eth.clone(), usb.clone()), Some(2_500_000));
        usb.carrier = false;
        assert_eq!(chosen(samples.clone(), eth.clone(), usb.clone()), Some(1_000_000));
        eth.carrier = false;
        assert_eq!(chosen(samples, eth, usb), None);
    }

    #[test]
    fn w52_ethernet_details_follow_the_unique_default_on_multihomed_reads() {
        let samples = multihomed_samples();
        let mut eth = witness(true, [4, 4]);
        let mut usb = witness(true, [4, 4]);
        usb.default4 = false;
        usb.ip4 = Some("/org/freedesktop/NetworkManager/IP4Config/11".into());
        usb.ip6 = Some("/org/freedesktop/NetworkManager/IP6Config/21".into());

        let ready = project_ethernet(samples.clone(), vec![eth.clone(), usb.clone()]).unwrap();
        assert_eq!(ready.status, EthernetStatus::Connected);
        let routes = ready.routes.unwrap();
        assert_eq!(routes.ipv4, "192.0.2.10/24");
        assert_eq!(routes.gateway4, "192.0.2.1");
        assert_eq!(routes.gateway6, None);
        assert_eq!(routes.dns, ["192.0.2.53", "2001:db8::53"]);

        // IPv6 may own the default via the other port; order is immaterial.
        eth.default4 = false;
        usb.default6 = true;
        let mut reversed = samples.clone();
        reversed.reverse();
        let moved = project_ethernet(reversed, vec![usb, eth]).unwrap().routes.unwrap();
        assert_eq!(moved.ipv4, "198.51.100.10/24");
        assert!(moved.gateway4.is_empty());
        assert_eq!(moved.ipv6, Some(("2001:db8:1::2".parse().unwrap(), 64)));
        assert_eq!(moved.gateway6, Some("fe80::2".parse().unwrap()));
        assert_eq!(moved.dns, ["198.51.100.53", "2001:db8:1::53"]);
    }

    #[test]
    fn w52_ethernet_details_never_merge_defaults_or_revive_a_retired_port() {
        let samples = multihomed_samples();
        let mut default4 = witness(true, [4, 4]);
        let mut local = witness(true, [4, 4]);
        local.default4 = false;
        let mut default6 = local.clone();
        default6.default6 = true;
        let mut incomplete = default4.clone();
        incomplete.ip4 = None;

        // No default, different v4/v6 owners, two v4 claimants, and an
        // unverifiable sole default must not project an arbitrary interface.
        for pair in [
            [local.clone(), local.clone()],
            [default4.clone(), default6],
            [default4.clone(), incomplete.clone()],
            [incomplete, local.clone()],
        ] {
            let result = project_ethernet(samples.clone(), Vec::from(pair)).unwrap();
            assert_eq!(result.status, EthernetStatus::Connected);
            assert_eq!(result.routes, None);
        }

        // Loss of carrier defeats the older activation and its default flag.
        default4.carrier = false;
        let remaining = project_ethernet(samples, vec![default4, local]).unwrap();
        assert_eq!(remaining.status, EthernetStatus::Connected);
        let routes = remaining.routes.unwrap();
        assert_eq!(routes.ipv4, "198.51.100.10/24");
        assert!(routes.gateway4.is_empty());
        assert_eq!(routes.gateway6, None);
        assert_eq!(routes.dns, ["198.51.100.53", "2001:db8:1::53"]);
    }

    #[test]
    fn w49_ethernet_refuses_half_records_and_never_crosses_active_ports() {
        assert!(ethernet_samples(&format!("{WIRED}{WIRED}")).is_none());
        assert!(ethernet_samples(&format!("{WIRED}GENERAL.DEVICE:eth-fixture\n")).is_none());
        let virtual_device = WIRED.replace("TYPE:ethernet", "TYPE:bridge");
        assert!(ethernet_samples(&virtual_device).is_none());
        let second = WIRED.replace("eth-fixture", "usb-fixture").replace("Devices/5", "Devices/6")
            .replace("ActiveConnection/8", "ActiveConnection/12");
        let two_ports = ethernet_samples(&format!("{WIRED}{second}")).unwrap();
        let result = project_ethernet(two_ports, vec![witness(true, [4, 4]), witness(true, [4, 4])]).unwrap();
        assert_eq!(result.status, EthernetStatus::Connected);
        assert!(result.routes.is_none(), "multiple leases must not share addresses or gateways");
    }

    #[test]
    fn w52_m28e_ethernet_single_family_no_internet_and_incomplete_dhcp() {
        let sample = ethernet_samples(WIRED).unwrap();
        // IPv4-only Ethernet with explicit NONE on IPv4 and UNKNOWN on absent IPv6.
        let mut v4_only = EthernetWitness {
            carrier: true,
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
            ip6: None,
            default4: false,
            default6: false,
            connectivity: [1, 0],
        };
        let res = project_ethernet(sample.clone(), vec![v4_only.clone()]).unwrap();
        assert_eq!(res.status, EthernetStatus::NoInternet);
        assert_eq!(res.routes.as_ref().unwrap().ipv4, "192.0.2.10/24");
        assert!(res.routes.as_ref().unwrap().gateway4.is_empty());

        // Contradictory default or positive connectivity on the absent family stays Connected.
        for contradiction in [
            EthernetWitness { default6: true, ..v4_only.clone() },
            EthernetWitness { connectivity: [1, 4], ..v4_only.clone() },
            EthernetWitness { ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()), ..v4_only.clone() },
        ] {
            assert_eq!(project_ethernet(sample.clone(), vec![contradiction]).unwrap().status, EthernetStatus::Connected);
        }

        // IPv6-only Ethernet with explicit NONE on IPv6 and UNKNOWN on absent IPv4.
        let v6_only = EthernetWitness {
            carrier: true,
            ip4: None,
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()),
            default4: false,
            default6: false,
            connectivity: [0, 1],
        };
        let res = project_ethernet(sample.clone(), vec![v6_only]).unwrap();
        assert_eq!(res.status, EthernetStatus::NoInternet);
        assert!(res.routes.as_ref().unwrap().ipv4.is_empty());
        assert_eq!(res.routes.as_ref().unwrap().ipv6.unwrap().0.to_string(), "2001:db8::2");

        // Incomplete DHCP (link-local IPv4 only, no gateway) with IPv4 NONE -> NoInternet.
        let link_local = WIRED.replace("192.0.2.10/24", "169.254.10.2/16");
        let ll_sample = ethernet_samples(&link_local).unwrap();
        assert_eq!(project_ethernet(ll_sample, vec![v4_only.clone()]).unwrap().status, EthernetStatus::NoInternet);

        // Incomplete DHCP with no usable IPv4 address yet and [1, 0] does not claim NoInternet.
        let no_ip4 = WIRED.replace("IP4.ADDRESS[1]:192.0.2.10/24\n", "");
        let no_ip4_sample = ethernet_samples(&no_ip4).unwrap();
        v4_only.connectivity = [1, 0];
        assert_eq!(project_ethernet(no_ip4_sample, vec![v4_only]).unwrap().status, EthernetStatus::Connected);
    }
}

/// A link lease is not a proof of Internet access. Connectivity here is the
/// optional, per-device NetworkManager readback, never inferred from SSID,
/// an address, or a successful read on another interface.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WifiLinkReadback {
    Unknown,
    Offline,
    Transition,
    Ambiguous,
    NoInternet(WifiConnectionDetail),
    Portal(WifiConnectionDetail),
    Limited(WifiConnectionDetail),
    NoDnsReported(WifiConnectionDetail),
    DnsLookupFailed(WifiConnectionDetail),
    Associated(WifiConnectionDetail),
    Full(WifiConnectionDetail),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiLinkReadback {
    fn into_detail(self) -> Option<WifiConnectionDetail> {
        match self {
            Self::Unknown | Self::Offline | Self::Transition | Self::Ambiguous => None,
            Self::NoInternet(d) | Self::Portal(d) | Self::Limited(d) |
            Self::NoDnsReported(d) | Self::DnsLookupFailed(d) |
            Self::Associated(d) | Self::Full(d) => Some(d),
        }
    }
}

/// Parse the latest complete per-interface record. Older IPs, gateways and
/// resolvers are not copied across reconnects, even under the same profile.
/// Reporting absent resolvers is deliberately not a claim that a query failed.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn parse_nmcli_wifi_readback(raw: &str) -> WifiLinkReadback {
    nmcli_wifi_readback_with_dns(raw, None, std::time::Instant::now())
}

/// Evidence from a failed lookup explicitly bound to this activation. An
/// unscoped/system-wide lookup cannot diagnose this Wi-Fi interface.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) struct WifiDnsFailure<'a> {
    pub(crate) device: &'a str,
    pub(crate) activation_path: &'a str,
    pub(crate) observed_at: std::time::Instant,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct NmcliDeviceSample {
    detail: WifiConnectionDetail,
    ipv6: WifiIpv6Readback,
    kind: String,
    state: Option<u32>,
    connectivity: [Option<u8>; 2],
    dns_invalid: [bool; 2],
    dns_foreign_zone: bool,
    device_path: String,
    activation_path: String,
    identity_changed: bool,
    duplicate_device: bool,
    // A different Wi-Fi interface is changing state. Keep the old
    // association available for generic diagnostics, not a scoped receipt
    // paired with separately sampled status during this transition.
    competing_transition: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NmcliDeviceSample {
    fn clear_lease(&mut self) {
        self.detail.ssid.clear();
        self.detail.ip4_address.clear();
        self.detail.gateway.clear();
        self.detail.dns.clear();
        self.ipv6 = WifiIpv6Readback::default();
        self.connectivity = [None; 2];
        self.dns_invalid = [false; 2];
        self.dns_foreign_zone = false;
    }

    fn is_wifi(&self) -> bool {
        matches!(self.kind.as_str(), "wifi" | "802-11-wireless")
    }

    fn is_ethernet(&self) -> bool {
        matches!(self.kind.as_str(), "ethernet" | "802-3-ethernet")
    }
}

// Keep the existing public bound, but only after authenticating each
// family's config on this interface. Keep input order and let a lone
// resolver from the other admitted family displace the last entry if needed.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn bound_scoped_dns(dns: &mut Vec<String>, config_present: [bool; 2]) {
    use std::net::IpAddr;
    const DISPLAY_LIMIT: usize = 8;
    dns.retain(|server| match server.parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => config_present[0],
        Ok(IpAddr::V6(_)) => config_present[1],
        Err(_) => false,
    });
    if dns.len() > DISPLAY_LIMIT {
        // Every retained string parses; ':' distinguishes canonical IPv6
        // (including embedded IPv4 syntax) from an IPv4 literal.
        let first_v6 = dns[0].contains(':');
        if dns[..DISPLAY_LIMIT].iter().all(|ip| ip.contains(':') == first_v6)
            && let Some(later) = (DISPLAY_LIMIT..dns.len()).find(|i| dns[*i].contains(':') != first_v6)
        {
            dns.swap(DISPLAY_LIMIT - 1, later);
        }
        dns.truncate(DISPLAY_LIMIT);
    }
}

/// Reduce a single read to the latest whole record per interface. The
/// Ethernet consumer also rejects duplicate device records within that read.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn nmcli_device_samples(raw: &str) -> std::collections::BTreeMap<String, NmcliDeviceSample> {
    fn finish(
        sample: &mut NmcliDeviceSample,
        latest: &mut std::collections::BTreeMap<String, NmcliDeviceSample>,
    ) {
        let mut row = std::mem::take(sample);
        if !is_valid_net_device(&row.detail.device) {
            return;
        }
        if row.kind.is_empty() && latest.get(&row.detail.device).is_some_and(|old| old.is_wifi()) {
            // A partial replacement is not evidence of connection or
            // disconnection. Remember only that this slot is unresolved Wi-Fi.
            row.kind = "wifi".to_owned();
            row.state = None;
            row.clear_lease();
        }
        if let Some(old) = latest.get(&row.detail.device) {
            row.duplicate_device = true;
            if row.kind.is_empty() && old.is_ethernet() {
                // An incomplete replacement must not revive older wired/IP evidence.
                row.kind = "ethernet".to_owned();
                row.clear_lease();
            }
        }
        latest.insert(row.detail.device.clone(), row);
    }

    fn indexed(key: &str, field: &str) -> bool {
        key == field
            || key
                .strip_prefix(field)
                .and_then(|s| s.strip_prefix('['))
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    }

    fn ipv4(s: &str, cidr: bool) -> bool {
        let ip = if let Some((ip, prefix)) = s.split_once('/') {
            if !cidr || !prefix.parse::<u8>().is_ok_and(|n| n <= 32) {
                return false;
            }
            ip
        } else {
            s
        };
        ip.parse::<std::net::Ipv4Addr>().is_ok_and(|a| !a.is_unspecified())
    }


    fn ipv6(value: &str, device: &str) -> Option<std::net::Ipv6Addr> {
        let (literal, zone) = value.split_once('%').map_or((value, None), |(ip, zone)| (ip, Some(zone)));
        let address = literal.parse::<std::net::Ipv6Addr>().ok()?;
        ipv6_scope_rank(address)?;
        // A scope supplied by the record must name this same interface. Bare
        // link-local literals stay tied to the record; display can append the
        // independently witnessed interface, never another default route.
        if let Some(zone) = zone {
            if !address.is_unicast_link_local() || !is_valid_net_device(device) || zone != device {
                return None;
            }
        }
        Some(address)
    }

    fn dns_field(key: &str) -> Option<(usize, &'static str)> {
        ["IP4.DNS", "IP6.DNS"].into_iter().enumerate()
            .find(|&(_, field)| key.starts_with(field))
    }

    let mut row = NmcliDeviceSample::default();
    let mut latest = std::collections::BTreeMap::new();
    for line in raw.lines().map(str::trim) {
        if line.is_empty() {
            finish(&mut row, &mut latest);
            continue;
        }
        let fields = unescape_nmcli_terse_fields(line);
        if fields.len() < 2 {
            if let Some((family, _)) = dns_field(line) {
                row.dns_invalid[family] = true;
            }
            continue;
        }
        let key = fields[0].trim();
        let value = fields[1..].join(":");
        let value = value.trim();
        match key {
            "GENERAL.DEVICE" => {
                finish(&mut row, &mut latest);
                row.detail.device = value.to_owned();
            }
            "GENERAL.TYPE" => {
                let kind = value.to_ascii_lowercase();
                if !row.kind.is_empty() && kind != row.kind {
                    row.clear_lease();
                    row.activation_path.clear();
                    row.identity_changed = true;
                }
                row.kind = kind;
            }
            "GENERAL.STATE" => {
                let state = value.split_whitespace().next().and_then(|v| v.parse().ok());
                if row.state.is_some() && state != row.state {
                    row.clear_lease();
                    row.activation_path.clear();
                    row.identity_changed = true;
                }
                row.state = state;
            }
            "GENERAL.DBUS-PATH" => {
                if !row.device_path.is_empty() && value != row.device_path {
                    row.clear_lease();
                    row.activation_path.clear();
                    row.identity_changed = true;
                }
                row.device_path = value.to_owned();
            }
            "GENERAL.CON-PATH" => {
                // A new activation on the same interface is a new lease.
                if !row.activation_path.is_empty() && value != row.activation_path {
                    row.clear_lease();
                    row.identity_changed = true;
                }
                row.activation_path = value.to_owned();
            }
            "GENERAL.IP4-CONNECTIVITY" | "GENERAL.IP6-CONNECTIVITY" => {
                let family = if key == "GENERAL.IP6-CONNECTIVITY" { 1 } else { 0 };
                row.connectivity[family] = value
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u8>().ok())
                    .filter(|&status| (1..=4).contains(&status));
            }
            "GENERAL.CONNECTION" => {
                row.detail.ssid = if value == "--" || value.chars().any(char::is_control) {
                    String::new()
                } else {
                    value.to_owned()
                };
            }
            _ if indexed(key, "IP4.ADDRESS") => {
                if let Some(rank) = ipv4_host_rank(value)
                    && ipv4_host_rank(&row.detail.ip4_address).is_none_or(|old| rank > old)
                {
                    row.detail.ip4_address = value.to_owned();
                }
            }
            "IP4.GATEWAY" => {
                row.detail.gateway = if ipv4(value, false) {
                    value.to_owned()
                } else {
                    String::new()
                };
            }
            _ if indexed(key, "IP6.ADDRESS") => {
                // Select the highest actual scope, independently of row order.
                // Preserve a local-only address without claiming global access.
                if let Some((ip, bits)) = value.split_once('/')
                    && let Some(address) = ipv6(ip, &row.detail.device)
                    && let Ok(prefix) = bits.parse::<u8>()
                    && prefix <= 128
                    && row.ipv6.address.is_none_or(|(old, _)| {
                        ipv6_scope_rank(address) > ipv6_scope_rank(old)
                    })
                {
                    row.ipv6.address = Some((address, prefix));
                }
            }
            "IP6.GATEWAY" => {
                row.ipv6.gateway = ipv6(value, &row.detail.device);
            }
            _ => {
                let Some((family, field)) = dns_field(key) else { continue };
                if key == field && matches!(value, "" | "--") {
                    continue;
                }
                let v6 = family == 1;
                let ip = if !indexed(key, field) {
                    None
                } else if v6 {
                    // A well-formed link-local resolver explicitly belongs to its zone.
                    // Ignore another port's entry without discarding good entries here.
                    // Its presence cannot prove an empty resolver list for this lease.
                    if let Some((_, zone)) = value.split_once('%')
                        && zone != row.detail.device
                        && ipv6(value, zone).is_some()
                    {
                        row.dns_foreign_zone = true;
                        continue;
                    }
                    ipv6(value, &row.detail.device).map(std::net::IpAddr::V6)
                } else {
                    value.parse::<std::net::Ipv4Addr>().ok().filter(|ip| !ip.is_unspecified())
                        .map(std::net::IpAddr::V4)
                };
                if let Some(ip) = ip {
                    let server = ip.to_string();
                    // Reserve independent capacity while the family proofs
                    // are pending; a long v4 list must not consume all v6 slots.
                    if !row.detail.dns.contains(&server)
                        && row.detail.dns.iter().filter(|s| s.contains(':') == v6).count() < 8
                    {
                        row.detail.dns.push(server);
                    }
                } else {
                    row.dns_invalid[family] = true;
                }
            }
        }
    }
    finish(&mut row, &mut latest);
    latest
}

/// An update on another device cannot extend the Wi-Fi association lease.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn select_nmcli_wifi(raw: &str) -> Result<NmcliDeviceSample, WifiLinkReadback> {
    let mut active = None;
    let mut transitioning = false;
    let mut disconnected = false;
    let mut unresolved = false;
    let mut incomplete = false;
    for sample in nmcli_device_samples(raw).into_values().filter(NmcliDeviceSample::is_wifi) {
        match sample.state {
            Some(100) => {
                if active.replace(sample).is_some() {
                    return Err(WifiLinkReadback::Ambiguous);
                }
            }
            Some(40..=99 | 110) => transitioning = true,
            Some(30) => disconnected = true,
            // Unmanaged, temporarily unavailable, failed or missing is not an
            // affirmative disconnection and must not reuse the previous lease.
            Some(10 | 20 | 120) => unresolved = true,
            _ => {
                unresolved = true;
                incomplete = true;
            }
        }
    }
    if incomplete && active.is_some() {
        // A competing Wi-Fi record without a known state cannot establish a
        // unique active interface. A wired device is filtered out above.
        return Err(WifiLinkReadback::Unknown);
    }
    active.map(|mut sample| {
        sample.competing_transition = transitioning;
        sample
    }).ok_or(if transitioning {
        WifiLinkReadback::Transition
    } else if disconnected && !unresolved {
        WifiLinkReadback::Offline
    } else {
        WifiLinkReadback::Unknown
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn nmcli_wifi_readback_with_dns(
    raw: &str,
    failed: Option<WifiDnsFailure<'_>>,
    now: std::time::Instant,
) -> WifiLinkReadback {
    let mut s = match select_nmcli_wifi(raw) {
        Ok(sample) => sample,
        Err(link) => return link,
    };
    let scoped_failure = failed.is_some_and(|receipt| {
        !s.identity_changed && !s.duplicate_device
            && receipt.device == s.detail.device
            && receipt.activation_path == s.activation_path
            && nm_object_path(
                &s.activation_path,
                "/org/freedesktop/NetworkManager/ActiveConnection/",
            )
            && now
                .checked_duration_since(receipt.observed_at)
                .is_some_and(|age| age < std::time::Duration::from_secs(2))
    });
    // A missing family is unknown, not "none". One fully connected family
    // rules out presenting the other family's "none" / limited as link-wide.
    let mut connectivity = s.connectivity;
    if connectivity[1] == Some(4) && !s.ipv6.has_global_address() { connectivity[1] = None; }
    bound_scoped_dns(&mut s.detail.dns, [true, true]);
    match WifiReachability::classify(connectivity) {
        WifiReachability::NoInternet => WifiLinkReadback::NoInternet(s.detail),
        WifiReachability::Portal => WifiLinkReadback::Portal(s.detail),
        WifiReachability::Limited => WifiLinkReadback::Limited(s.detail),
        _ if scoped_failure => WifiLinkReadback::DnsLookupFailed(s.detail),
        WifiReachability::Full => WifiLinkReadback::Full(s.detail),
        _ if s.detail.dns.is_empty() => WifiLinkReadback::NoDnsReported(s.detail),
        _ => WifiLinkReadback::Associated(s.detail),
    }
}

/// Compatibility projection for the existing worker: preserve local route
/// evidence on a limited/portal link but publish no lease when offline or ambiguous.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn parse_nmcli_device_detail(raw: &str) -> Option<WifiConnectionDetail> {
    parse_nmcli_wifi_readback(raw).into_detail()
}

/// Build safe argv for `nmcli dev wifi list` (no shell interpolation).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_wifi_scan_args(rescan: bool) -> Vec<String> {
    vec![
        "--wait".into(),
        if rescan { "10" } else { "2" }.into(),
        "--colors".into(),
        "no".into(),
        "-t".into(),
        "-f".into(),
        "IN-USE,SSID,BSSID,SIGNAL,FREQ,SECURITY".into(),
        "dev".into(),
        "wifi".into(),
        "list".into(),
        "--rescan".into(),
        if rescan { "yes" } else { "no" }.into(),
    ]
}

/// Build safe argv for `nmcli connection show` (saved Wi-Fi profiles).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_saved_wifi_args() -> Vec<String> {
    vec![
        "--wait".into(),
        "2".into(),
        "--colors".into(),
        "no".into(),
        "-t".into(),
        "-f".into(),
        "NAME,UUID,TYPE,ACTIVE".into(),
        "connection".into(),
        "show".into(),
    ]
}

/// Build safe argv to connect to a visible open Wi-Fi network (uses `--` against `-` SSIDs).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_connect_open_args(ssid: &str) -> Result<Vec<String>, &'static str> {
    let clean = validate_wifi_ssid(ssid)?;
    Ok(vec![
        "--wait".into(),
        "15".into(),
        "--colors".into(),
        "no".into(),
        "device".into(),
        "wifi".into(),
        "connect".into(),
        "--".into(),
        clean.into(),
    ])
}

/// Build safe argv to create a Wi-Fi connection profile using explicit property keywords
/// after `--` so SSIDs starting with `-` can never inject flags, and zero PSK appears in argv.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_add_profile_args(
    ssid: &str,
    security: WifiSecurity,
    hidden: bool,
) -> Result<Vec<String>, &'static str> {
    let clean = validate_wifi_ssid(ssid)?;
    // This UI supplies only a personal-passphrase credential. Do not create a
    // different kind of profile for an unsupported enterprise/legacy network.
    match security {
        WifiSecurity::Open | WifiSecurity::Wpa2 | WifiSecurity::Wpa3 => {}
        WifiSecurity::Enterprise | WifiSecurity::Wep | WifiSecurity::Unknown => {
            return Err("This security mode requires a separately configured network profile");
        }
    }
    let mut args = vec![
        "--wait".into(),
        "5".into(),
        "--colors".into(),
        "no".into(),
        "connection".into(),
        "add".into(),
        "type".into(),
        "wifi".into(),
        "ifname".into(),
        "*".into(),
        "--".into(),
        "connection.id".into(),
        clean.into(),
        "wifi.ssid".into(),
        clean.into(),
    ];
    if hidden {
        args.push("wifi.hidden".into());
        args.push("yes".into());
    }
    if security.requires_password() {
        args.push("wifi-sec.key-mgmt".into());
        args.push(security.nmcli_key_mgmt().into());
    }
    Ok(args)
}

/// Extract the newly created connection UUID from `nmcli connection add` stdout.
/// Accepts either real NetworkManager output (`Connection '<name>' (<uuid>) successfully added.`)
/// or a bare trimmed UUID line, scanning parenthesized tokens right-to-left (after the final
/// closing quote when present) so SSIDs containing parentheses such as `Cafe (Guest)` or
/// `MyWiFi (a-b)` can never hijack UUID extraction.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn extract_nmcli_added_uuid(raw: &str) -> Option<String> {
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if is_valid_nmcli_uuid(line) {
            return Some(line.to_owned());
        }
        let tail = match line.rfind('\'') {
            Some(quote_idx) => &line[quote_idx + 1..],
            None => line,
        };
        let mut end = tail.len();
        while let Some(close_idx) = tail[..end].rfind(')') {
            if let Some(open_idx) = tail[..close_idx].rfind('(') {
                let candidate = tail[open_idx + 1..close_idx].trim();
                if is_valid_nmcli_uuid(candidate) {
                    return Some(candidate.to_owned());
                }
                end = open_idx;
            } else {
                break;
            }
        }
    }
    None
}

/// Build safe argv to activate a saved Wi-Fi profile by validated UUID, optionally reading
/// the PSK from an ephemeral `0o600` `passwd-file` (zero PSK in argv).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_up_uuid_args(
    uuid: &str,
    passwd_file: Option<&str>,
) -> Result<Vec<String>, &'static str> {
    if !is_valid_nmcli_uuid(uuid) {
        return Err("Invalid NetworkManager connection UUID");
    }
    let mut args = vec![
        "--wait".into(),
        "15".into(),
        "--colors".into(),
        "no".into(),
        "connection".into(),
        "up".into(),
        "uuid".into(),
        uuid.into(),
    ];
    if let Some(pf) = passwd_file {
        if pf.is_empty() || pf.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("Invalid passwd-file path");
        }
        args.push("passwd-file".into());
        args.push(pf.into());
    }
    Ok(args)
}

/// Build safe argv to delete/forget a saved Wi-Fi profile strictly by validated UUID.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_delete_uuid_args(uuid: &str) -> Result<Vec<String>, &'static str> {
    if !is_valid_nmcli_uuid(uuid) {
        return Err("Invalid NetworkManager connection UUID");
    }
    Ok(vec![
        "--wait".into(),
        "5".into(),
        "--colors".into(),
        "no".into(),
        "connection".into(),
        "delete".into(),
        "uuid".into(),
        uuid.into(),
    ])
}

/// Build safe argv to disconnect an active Wi-Fi interface.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_nmcli_disconnect_device_args(device: &str) -> Result<Vec<String>, &'static str> {
    if !is_valid_net_device(device) {
        return Err("Invalid network device name");
    }
    Ok(vec![
        "--wait".into(),
        "5".into(),
        "--colors".into(),
        "no".into(),
        "device".into(),
        "disconnect".into(),
        device.into(),
    ])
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
    fn m52n_nonfinite_chrony_offset_does_not_certify_ntp_during_recovery() {
        // This parser feeds the actual diagnostic report; a nonfinite sample
        // must remain explicit unusable evidence, not disappear as "missing".
        let td=parse_timedatectl_show("NTPSynchronized=yes\nTimezone=Asia/Kolkata\n");
        for bad in ["NaN","inf","-inf"] {
            let raw=format!("Reference ID : A29FC801 (fixture)\nStratum : 4\nRef time (UTC) : Wed Dec 16 12:24:05 2026\nSystem time : {bad} seconds slow of NTP time\nLeap status : Normal\n");
            let tracking=parse_chronyc_tracking(&raw);
            assert!(ClockSyncReport::evaluate(Some(&td),Some(&tracking),Some(MIN_VALID_UNIX_SECS+100_000)).is_waiting_for_ntp(),"nonfinite offset cannot be diagnosed as synced: {bad}");
            assert!(tracking.system_time_offset_secs.is_some_and(|v| !v.is_finite()));
            assert_eq!(tracking.is_synchronized(),Some(false));
        }
        let recovered=parse_chronyc_tracking("Reference ID : A29FC801 (fixture)\nStratum : 4\nRef time (UTC) : Wed Dec 16 12:24:05 2026\nSystem time : 0.04 seconds fast of NTP time\nLeap status : Normal\n");
        assert_eq!(recovered.is_synchronized(),Some(true));
        assert!(ClockSyncReport::evaluate(Some(&td),Some(&recovered),Some(MIN_VALID_UNIX_SECS+100_000)).is_synced());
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

    #[test]
    fn wifi_scan_preserves_measured_zero_and_rejects_invalid_signal() {
        for (raw, expected) in [
            ("0", Some(0)), ("39", Some(39)), ("40", Some(40)),
            ("70", Some(70)), ("100", Some(100)), ("", None),
            ("invalid", None), ("-1", None), ("101", None), ("255", None), ("256", None),
        ] {
            let scan = format!(" :fixture:fake-id:{raw}:2412 MHz:--");
            let rows = parse_nmcli_wifi_scan(&scan, &[]);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].signal, expected);
        }
        let rows = parse_nmcli_wifi_scan(
            " :fixture:invalid-id:101:2412 MHz:--\n :fixture:known-id:39:2412 MHz:--",
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].signal, Some(39));
        assert_eq!(rows[0].bssid, "known-id");
    }

    #[test]
    fn nmcli_wifi_scan_parser_handles_escaped_colons_bands_and_wpa3() {
        let saved_raw = "\
Home\\:5G:550e8400-e29b-41d4-a716-446655440000:802-11-wireless:yes
CafeNet:6ba7b810-9dad-11d1-80b4-00c04fd430c8:802-11-wireless:no
Wired:7ca7b810-9dad-11d1-80b4-00c04fd430c8:802-3-ethernet:yes
BadUuid:../evil:802-11-wireless:no
";
        let saved = parse_nmcli_saved_wifi(saved_raw);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].name, "Home:5G");
        assert!(saved[0].active);
        assert_eq!(saved[1].name, "CafeNet");
        assert!(!saved[1].active);

        let scan_raw = "\
*:Home\\:5G:AA\\:BB\\:CC\\:DD\\:EE\\:FF:82:5180 MHz:WPA2 WPA3
 :Home\\:5G:11\\:22\\:33\\:44\\:55\\:66:95:2437 MHz:WPA2
 :CafeNet:22\\:33\\:44\\:55\\:66\\:77:64:6115 MHz:--
 :--help:33\\:44\\:55\\:66\\:77\\:88:50:2412 MHz:WPA2
 : :44\\:55\\:66\\:77\\:88\\:99:70:5200 MHz:WPA2
";
        let nets = parse_nmcli_wifi_scan(scan_raw, &saved);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "Home:5G");
        assert!(nets[0].in_use);
        assert!(nets[0].saved);
        assert_eq!(nets[0].band, WifiBand::Ghz5);
        assert_eq!(nets[0].security, WifiSecurity::Wpa3);
        assert_eq!(
            nets[0].saved_uuid.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );

        assert_eq!(nets[1].ssid, "CafeNet");
        assert!(nets[1].saved);
        assert_eq!(nets[1].band, WifiBand::Ghz6);
        assert_eq!(nets[1].security, WifiSecurity::Open);

        assert_eq!(nets[2].ssid, "--help");
        assert_eq!(nets[2].band, WifiBand::Ghz24);
        assert_eq!(nets[2].security, WifiSecurity::Wpa2);
    }


    #[test]
    fn wifi_scan_keeps_measured_zero_distinct_from_missing_or_invalid() {
        let scan = concat!(
            " :zero:probe0:0:2412:--\n",
            " :max:probe1:100:2412:--\n",
            " :empty:probe2::2412:--\n",
            " :invalid:probe3:bad:2412:--\n",
            " :outside:probe4:101:2412:--\n",
            " :duplicate:probe5:0:2412:--\n",
            " :duplicate:probe6:999:2412:--\n",
        );
        let nets = parse_nmcli_wifi_scan(scan, &[]);
        let reading = |label: &str| nets.iter().find(|n| n.ssid == label).unwrap().signal;
        assert_eq!(reading("zero"), Some(0));
        assert_eq!(reading("max"), Some(100));
        assert_eq!(reading("duplicate"), Some(0));
        for name in ["empty", "invalid", "outside"] {
            assert_eq!(reading(name), None);
        }
        assert_eq!(nets[0].ssid, "max");
        assert!(nets.iter().take(3).all(|n| n.signal.is_some()));
    }

    #[test]
    fn hidden_profiles_keep_ssid_bytes_and_refuse_unsupported_security() {
        let ssid = " Test network ";
        let args = build_nmcli_add_profile_args(ssid, WifiSecurity::Wpa3, true).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["wifi.ssid", ssid]));
        assert!(args.windows(2).any(|pair| pair == ["wifi.hidden", "yes"]));
        for security in [WifiSecurity::Wep, WifiSecurity::Unknown, WifiSecurity::Enterprise] {
            assert!(build_nmcli_add_profile_args(ssid, security, true).is_err());
        }
        assert!(validate_wifi_ssid("test\u{85}ssid").is_err());
        assert!(!is_valid_nmcli_uuid("ab-cd"));
    }

    #[test]
    fn a_stale_chrony_reference_cannot_certify_recovered_time() {
        let chrony = ChronyTrackingInfo { has_reference: true, stratum: Some(2),
            leap_synchronized: true, ref_year: Some(1970), ..Default::default() };
        let td = TimedatectlInfo { ntp_synchronized: Some(true), ..Default::default() };
        assert!(ClockSyncReport::evaluate(Some(&td), Some(&chrony), Some(MIN_VALID_UNIX_SECS)).is_waiting_for_ntp());
    }

    #[test]
    fn wifi_validators_and_nmcli_builders_prevent_injection_and_secret_leaks() {
        assert!(is_valid_nmcli_uuid("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!is_valid_nmcli_uuid(""));
        assert!(!is_valid_nmcli_uuid("-550e8400-e29b"));
        assert!(!is_valid_nmcli_uuid("550e8400;rm -rf /"));
        assert!(!is_valid_nmcli_uuid("not-a-hex-uuid"));

        assert!(validate_wifi_ssid("ValidSSID").is_ok());
        assert!(validate_wifi_ssid("--help").is_ok());
        assert!(validate_wifi_ssid("").is_err());
        assert!(validate_wifi_ssid("bad\nssid").is_err());
        assert!(validate_wifi_ssid("bad\0ssid").is_err());
        assert!(validate_wifi_ssid(&"a".repeat(33)).is_err());

        assert!(validate_wifi_psk("short").is_err());
        assert!(validate_wifi_psk("super\nsecret12").is_err());
        assert!(validate_wifi_psk("super\rsecret12").is_err());
        assert!(validate_wifi_psk("super\0secret12").is_err());
        let pf = format_nmcli_passwd_file("CorrectHorseBatteryStaple").unwrap();
        assert_eq!(pf, "802-11-wireless-security.psk:CorrectHorseBatteryStaple\n");

        // Dash-prefixed SSIDs are strictly placed after `--` and explicit keywords.
        let open_args = build_nmcli_connect_open_args("--help").unwrap();
        let sep_idx = open_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(open_args[sep_idx + 1], "--help");

        let add_args = build_nmcli_add_profile_args("--evil", WifiSecurity::Wpa3, true).unwrap();
        assert!(!add_args.iter().any(|a| a == "-g" || a == "--get-values"));
        let add_sep = add_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(add_args[add_sep + 1], "connection.id");
        assert_eq!(add_args[add_sep + 2], "--evil");
        assert!(add_args.windows(2).any(|w| w == ["wifi.hidden", "yes"]));
        assert!(add_args.windows(2).any(|w| w == ["wifi-sec.key-mgmt", "sae"]));

        let up_args = build_nmcli_up_uuid_args(
            "550e8400-e29b-41d4-a716-446655440000",
            Some("/run/user/1000/aurora-nm-psk.tmp"),
        )
        .unwrap();
        assert!(up_args.windows(2).any(|w| w == ["passwd-file", "/run/user/1000/aurora-nm-psk.tmp"]));
        assert!(!up_args.iter().any(|a| a.contains("CorrectHorseBatteryStaple")));

        assert!(build_nmcli_delete_uuid_args("--all").is_err());
        assert_eq!(
            redact_wifi_secret("auth failed for MySecret123!", "MySecret123!"),
            "auth failed for [REDACTED]"
        );
    }

    #[test]
    fn parse_nmcli_device_detail_extracts_ip_gateway_and_dns() {
        let raw = "\
GENERAL.DEVICE:lo
GENERAL.TYPE:loopback
GENERAL.STATE:10 (unmanaged)
GENERAL.CONNECTION:--

GENERAL.DEVICE:wlan0
GENERAL.TYPE:wifi
GENERAL.STATE:100 (connected)
GENERAL.CONNECTION:Home\\:5G
IP4.ADDRESS[1]:192.168.1.42/24
IP4.GATEWAY:192.168.1.1
IP4.DNS[1]:1.1.1.1
IP4.DNS[2]:8.8.8.8
";
        let detail = parse_nmcli_device_detail(raw).expect("expected active wifi detail");
        assert_eq!(detail.device, "wlan0");
        assert_eq!(detail.ssid, "Home:5G");
        assert_eq!(detail.ip4_address, "192.168.1.42/24");
        assert_eq!(detail.gateway, "192.168.1.1");
        assert_eq!(detail.dns, vec!["1.1.1.1", "8.8.8.8"]);
    }

    #[test]
    fn w52_ipv4_display_prefers_unicast_in_either_order_and_keeps_first_tie() {
        let interface = concat!(
            "GENERAL.DEVICE:fixture0\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/4\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
            // Link-wide NoInternet needs an explicit negative result from both families.
            "GENERAL.IP4-CONNECTIVITY:1\n",
            "GENERAL.IP6-CONNECTIVITY:1\n",
        );
        let local = "169.254.20.8/16";
        let preferred = "192.0.2.42/24";
        for (first, second) in [(local, preferred), (preferred, local)] {
            let fields = format!(
                "IP4.ADDRESS[1]:{first}\nIP4.ADDRESS[2]:{second}\n\
                 IP4.ADDRESS[3]:198.51.100.8/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n"
            );
            let wifi = format!("{interface}GENERAL.TYPE:wifi\n{fields}");
            let WifiLinkReadback::NoInternet(detail) = parse_nmcli_wifi_readback(&wifi) else {
                panic!("an address alone must not change reachability");
            };
            assert_eq!(detail.ip4_address, preferred);
            assert_eq!(detail.gateway, "192.0.2.1");
            assert_eq!(detail.dns, ["192.0.2.53"]);

            let wired = format!("{interface}GENERAL.TYPE:ethernet\n{fields}");
            let samples = ethernet_samples(&wired).expect("current wired record");
            let [sample] = samples.as_slice() else { panic!("expected one wired sample") };
            assert_eq!(sample.routes.ipv4, preferred);
            assert_eq!(sample.routes.gateway4, "192.0.2.1");
            assert_eq!(sample.routes.dns, ["192.0.2.53"]);
        }
    }

    #[test]
    fn w52_wifi_reachability_requires_usable_same_family_address_before_aggregation(){
        use WifiReachability::*;
        let witness=|connectivity|WifiRouteWitness{ap:Some("fixture-ap".into()),
            ip4:Some("fixture-ip4".into()),ip6:Some("fixture-ip6".into()),
            default4:false,default6:false,connectivity};
        let v6=|ip:&str|WifiIpv6Readback{address:Some((ip.parse().unwrap(),64)),gateway:None};
        let unknown6=WifiIpv6Readback::default();
        let check=|value,ip4:&str,ip6:&WifiIpv6Readback|{
            let w=witness(value);
            let detail=WifiConnectionDetail{device:"wlan-fixture".into(),ip4_address:ip4.into(),..Default::default()};
            w.stable_reachability(&w,&detail,ip6)
        };
        for invalid in ["","0.0.0.0/0","127.0.0.1/8","239.0.0.1/24","192.0.2.255/24","192.0.2.2/33"]{
            assert_eq!(check([Some(4),Some(0)],invalid,&v6("2001:db8::2")),Unknown);
            assert_eq!(check([Some(4),Some(3)],invalid,&v6("2001:db8::2")),Limited);
            assert_eq!(check([Some(2),Some(0)],invalid,&v6("2001:db8::2")),Unknown);
            assert_eq!(check([Some(3),Some(0)],invalid,&unknown6),Unknown);
            assert_eq!(check([Some(0),Some(4)],invalid,&v6("2001:db8::2")),Full);
        }
        assert_eq!(check([Some(4),Some(0)],"169.254.2.9/16",&unknown6),Unknown);
        assert_eq!(check([Some(3),Some(0)],"169.254.2.9/16",&unknown6),Limited);
        assert_eq!(check([Some(4),Some(0)],"10.8.0.9/24",&unknown6),Full);
        assert_eq!(check([Some(0),Some(4)],"10.8.0.9/24",&v6("fe80::2")),Unknown);
        assert_eq!(check([Some(0),Some(4)],"10.8.0.9/24",&v6("fd00::2")),Unknown);
        assert_eq!(check([Some(0),Some(4)],"10.8.0.9/24",&v6("::")),Unknown);
        assert_eq!(check([Some(0),Some(3)],"",&v6("fe80::2")),Limited);
        assert_eq!(check([Some(1),Some(1)],"",&unknown6),NoInternet);
        assert_eq!(check([Some(1),Some(0)],"",&unknown6),Unknown);
        let detail=WifiConnectionDetail{device:"wlan-fixture".into(),ip4_address:"192.0.2.41/24".into(),..Default::default()};
        let old=witness([Some(4),Some(0)]);
        assert_eq!(old.stable_reachability(&witness([Some(3),Some(0)]),&detail,&unknown6),Unknown);
        let mut replaced=old.clone();replaced.ip4=Some("replacement-ip4".into());
        assert_eq!(old.stable_reachability(&replaced,&detail,&unknown6),Unknown);
    }

    #[test]
    fn w52_single_family_wifi_none_requires_stable_local_association() {
        use WifiReachability::*;
        let v6 = WifiIpv6Readback {
            address: Some(("fe80::12".parse().unwrap(), 64)),
            gateway: None,
        };
        let empty_v6 = WifiIpv6Readback::default();
        let detail = WifiConnectionDetail::default();
        let associated = WifiRouteWitness {
            ap: Some("fixture-ap".into()),
            ip4: None,
            ip6: Some("fixture-ip6".into()),
            default4: false,
            default6: false,
            connectivity: [None, None],
        };
        // IPv6-only can stay locally associated with either no Internet or
        // no knowledge of Internet. Neither case borrows the old AP's state.
        assert_eq!(
            associated.stable_reachability(&associated, &detail, &v6),
            Unknown
        );
        let confirmed = WifiRouteWitness {
            connectivity: [None, Some(1)],
            ..associated.clone()
        };
        assert_eq!(
            confirmed.stable_reachability(&confirmed, &detail, &v6),
            NoInternet
        );
        assert_eq!(
            confirmed.stable_reachability(&confirmed, &detail, &empty_v6),
            Unknown
        );
        assert_eq!(
            associated.stable_reachability(&confirmed, &detail, &v6),
            Unknown
        );

        for contradiction in [
            WifiRouteWitness { default4: true, ..confirmed.clone() },
            WifiRouteWitness { connectivity: [Some(4), Some(1)], ..confirmed.clone() },
            WifiRouteWitness { ip4: Some("fixture-ip4".into()), ..confirmed.clone() },
        ] {
            assert_eq!(
                contradiction.stable_reachability(&contradiction, &detail, &v6),
                Unknown
            );
        }
        for replacement in [
            WifiRouteWitness { ap: Some("new-ap-same-ssid".into()), ..confirmed.clone() },
            WifiRouteWitness { ip6: Some("replacement-ip6".into()), ..confirmed.clone() },
            WifiRouteWitness { default6: true, ..confirmed.clone() },
        ] {
            assert_eq!(
                confirmed.stable_reachability(&replacement, &detail, &v6),
                Unknown
            );
        }

        let only_v4 = WifiRouteWitness {
            ip4: Some("fixture-ip4".into()),
            ip6: None,
            connectivity: [Some(1), Some(0)],
            ..associated
        };
        let v4_detail = WifiConnectionDetail {
            ip4_address: "192.0.2.4/24".into(),
            ..detail
        };
        assert_eq!(
            only_v4.stable_reachability(&only_v4, &v4_detail, &empty_v6),
            NoInternet
        );
    }

    #[test]
    fn w52_ipv4_display_keeps_unknown_ipv6_distinct_from_no_internet() {
        let link = concat!(
            "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.IP4-CONNECTIVITY:1 (none)\n",
            "IP4.DNS[1]:192.0.2.53\n",
        );
        for ipv6 in ["", "GENERAL.IP6-CONNECTIVITY:0 (unknown)\n"] {
            for (addresses, expected) in [
                ("", ""),
                ("IP4.ADDRESS[1]:169.254.20.8/16\n", "169.254.20.8/16"),
                (
                    "IP4.ADDRESS[1]:169.254.20.8/16\nIP4.ADDRESS[2]:192.0.2.42/24\n",
                    "192.0.2.42/24",
                ),
            ] {
                let input = format!("{link}{ipv6}{addresses}");
                let WifiLinkReadback::Associated(detail) = parse_nmcli_wifi_readback(&input) else {
                    panic!("IPv4 address and DNS data cannot decide an unknown IPv6 result");
                };
                assert_eq!(detail.ip4_address, expected);
                assert_eq!(detail.dns, ["192.0.2.53"]);
            }
        }
    }

    #[test]
    fn w52_ipv4_display_preserves_single_address_and_first_link_local() {
        let base = "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n";
        for addr in ["192.0.2.31/24", "192.0.2.1/31", "192.0.2.255/32", "192.0.2.255"] {
            let raw = format!("{base}IP4.ADDRESS[1]:{addr}\n");
            assert_eq!(parse_nmcli_device_detail(&raw).unwrap().ip4_address, addr);
        }
        let local = format!("{base}IP4.ADDRESS[1]:169.254.2.9/16\nIP4.ADDRESS[2]:169.254.2.8/16\n");
        assert_eq!(parse_nmcli_device_detail(&local).unwrap().ip4_address, "169.254.2.9/16");
    }

    #[test]
    fn w52_ipv4_display_ignores_bad_hosts_and_bad_cidr() {
        let base = "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n";
        for bad in [
            "0.0.0.0/0",
            "127.8.0.1/8",
            "239.0.0.1/24",
            "255.255.255.255",
            "192.0.2.127/25",
            "192.0.2.42/33",
            "192.0.2.42/+24",
            "192.0.2.42/24/1",
            "192.0.2.42/",
            "192.0.2.256/24",
        ] {
            let raw = format!("{base}IP4.ADDRESS[1]:{bad}\n");
            assert!(parse_nmcli_device_detail(&raw).unwrap().ip4_address.is_empty(), "{bad}");
            let with_local = format!("{raw}IP4.ADDRESS[2]:169.254.8.9/16\n");
            assert_eq!(parse_nmcli_device_detail(&with_local).unwrap().ip4_address, "169.254.8.9/16");
        }
    }

    #[test]
    fn w52_ipv4_display_never_ranks_an_address_from_a_retired_activation() {
        let old = concat!(
            "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/8\n",
            "IP4.ADDRESS[1]:192.0.2.42/24\n",
        );
        let changed = format!("{old}GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n");
        assert!(parse_nmcli_device_detail(&changed).unwrap().ip4_address.is_empty());
        let with_local = format!("{changed}IP4.ADDRESS[1]:169.254.6.7/16\n");
        assert_eq!(parse_nmcli_device_detail(&with_local).unwrap().ip4_address, "169.254.6.7/16");
    }

    #[test]
    fn w52_wifi_closing_lease_rejects_same_object_address_gateway_and_dns_changes() {
        let raw = concat!(
            "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/4\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
            "GENERAL.CONNECTION:fixture label\n",
            "IP4.ADDRESS[1]:192.0.2.41/24\nIP4.GATEWAY:192.0.2.1\n",
            "IP4.DNS[1]:192.0.2.53\n",
            "IP6.ADDRESS[1]:2001:db8::17/64\nIP6.GATEWAY:fe80::1\n",
            "IP6.DNS[1]:2001:db8::53\n",
        );
        let witness = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/6".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/7".into()),
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/3".into()),
            default4: true,
            default6: true,
            connectivity: [None, None],
        };
        let (link, detail, ipv6) = scoped_wifi_lease(raw).unwrap();
        let group = witness.finish(detail, ipv6, HttpProxyState::Unknown, None);
        let matches = |witness: &WifiRouteWitness, group: &ScopedWifiReadback, raw: &str| {
            let (closing_link, detail, ipv6) = scoped_wifi_lease(raw).unwrap();
            assert_eq!(closing_link, link);
            witness.same_lease_payload(group, detail, ipv6)
        };
        assert!(matches(&witness, &group, raw));
        assert!(matches(&witness, &group, &raw.replace("fixture label", "renamed fixture")));
        for (old, new) in [
            ("192.0.2.41/24", "192.0.2.72/24"),
            ("IP4.GATEWAY:192.0.2.1", "IP4.GATEWAY:192.0.2.2"),
            ("192.0.2.53", "192.0.2.54"),
            ("2001:db8::17/64", "2001:db8::17/56"),
            ("IP6.GATEWAY:fe80::1", "IP6.GATEWAY:fe80::2"),
            ("2001:db8::53", "2001:db8::54"),
        ] {
            let updated = raw.replace(old, new);
            assert_eq!(active_wifi_identity(&updated).as_ref(), Some(&link));
            assert!(!matches(&witness, &group, &updated), "{old}");
            let (_, detail, ipv6) = scoped_wifi_lease(&updated).unwrap();
            let refreshed = witness.finish(detail, ipv6, HttpProxyState::Unknown, None);
            assert!(matches(&witness, &refreshed, &updated));
        }

        let without_default4 = WifiRouteWitness { default4: false, ..witness };
        let (_, detail, ipv6) = scoped_wifi_lease(raw).unwrap();
        let group = without_default4.finish(detail, ipv6, HttpProxyState::Unknown, None);
        assert!(matches(
            &without_default4, &group,
            &raw.replace("IP4.GATEWAY:192.0.2.1", "IP4.GATEWAY:192.0.2.2"),
        ));
    }

    #[test]
    fn reconnect_drops_previous_lease_and_ambiguous_dual_wifi_is_not_guessed() {
        let old = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\nGENERAL.CONNECTION:old\nIP4.ADDRESS[1]:10.8.8.8/24\nIP4.DNS[1]:8.8.8.8\n";
        let disconnected = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:30 (disconnected)\n";
        assert_eq!(parse_nmcli_wifi_readback(&format!("{old}{disconnected}")), WifiLinkReadback::Offline);
        assert_eq!(parse_nmcli_wifi_readback(&format!("{old}GENERAL.STATE:50\n")), WifiLinkReadback::Transition);
        let new = format!("{old}{disconnected}GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\nGENERAL.CONNECTION:new\n");
        let WifiLinkReadback::NoDnsReported(detail) = parse_nmcli_wifi_readback(&new) else { panic!("old resolver retained") };
        assert!(detail.ip4_address.is_empty() && detail.dns.is_empty());
        assert_eq!(detail.ssid, "new");
        assert_eq!(parse_nmcli_wifi_readback(&format!("{old}{}", old.replace("wlan0", "wlan1"))), WifiLinkReadback::Ambiguous);
    }

    #[test]
    fn w38_route_bracket_drops_retired_wifi_records_without_borrowing_wired_data() {
        let first = concat!(
            "GENERAL.DEVICE:wlan-test\n",
            "GENERAL.TYPE:wifi\n",
            "GENERAL.STATE:100 (connected)\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/6\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
            "IP4.ADDRESS[1]:192.0.2.5/24\n",
            "IP4.GATEWAY:192.0.2.1\n",
            "IP4.DNS[1]:192.0.2.53\n",
        );
        let wired = concat!(
            "GENERAL.DEVICE:eth-test\n",
            "GENERAL.TYPE:ethernet\n",
            "GENERAL.STATE:100 (connected)\n",
            "IP4.GATEWAY:203.0.113.1\n",
            "IP4.DNS[1]:203.0.113.53\n",
        );
        let both = format!("{first}{wired}");
        assert_eq!(active_wifi_identity(&both).unwrap().device, "wlan-test");
        assert_eq!(parse_nmcli_device_detail(&both).unwrap().gateway, "192.0.2.1");

        let gone = format!(
            "{both}GENERAL.DEVICE:wlan-test\nGENERAL.TYPE:wifi\nGENERAL.STATE:20 (unavailable)\n"
        );
        assert_eq!(parse_nmcli_wifi_readback(&gone), WifiLinkReadback::Unknown);
        assert!(active_wifi_identity(&gone).is_none());
        let partial = format!("{both}GENERAL.DEVICE:wlan-test\nGENERAL.STATE:100\n");
        assert_eq!(parse_nmcli_wifi_readback(&partial), WifiLinkReadback::Unknown);
        assert!(active_wifi_identity(&partial).is_none());

        let new = first
            .replace("wlan-test", "wlan-new")
            .replace("/Devices/6", "/Devices/7")
            .replace("/ActiveConnection/9", "/ActiveConnection/10")
            .replace("192.0.2.", "198.51.100.");
        let moved = format!("{gone}{new}");
        let active = active_wifi_identity(&moved).expect("sole current Wi-Fi");
        assert_eq!(active.device, "wlan-new");
        assert!(active.device_path.ends_with("/7"));
        assert_eq!(parse_nmcli_device_detail(&moved).unwrap().gateway, "198.51.100.1");
        let competing = format!("{partial}{new}");
        assert_eq!(parse_nmcli_wifi_readback(&competing), WifiLinkReadback::Unknown);
        assert!(active_wifi_identity(&competing).is_none());

        let replaced = format!(
            "{first}GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/7\n\
             GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/10\n"
        );
        assert!(active_wifi_identity(&replaced).is_none());
        let retired = parse_nmcli_device_detail(&replaced).unwrap();
        assert!(retired.ip4_address.is_empty() && retired.gateway.is_empty());
        assert!(retired.dns.is_empty());
    }

    #[test]
    fn w40_scoped_wifi_does_not_adopt_competing_transitional_or_non_wifi_routes() {
        let wifi = concat!(
            "GENERAL.DEVICE:wlan-test\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/6\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
            "GENERAL.CONNECTION:Same name profile\n",
            "IP6.DNS[1]:2001\\:db8\\:\\:53\n",
        );
        let non_wifi = concat!(
            "GENERAL.DEVICE:eth-test\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100\n",
            "IP4.ADDRESS[1]:192.0.2.21/24\nIP4.GATEWAY:192.0.2.1\n",
            "IP4.DNS[1]:192.0.2.53\n",
            "GENERAL.DEVICE:tun-test\nGENERAL.TYPE:tun\nGENERAL.STATE:100\n",
            "IP4.ADDRESS[1]:198.51.100.21/24\nIP4.GATEWAY:198.51.100.1\n",
            "IP4.DNS[1]:198.51.100.53\n",
        );
        let current = format!("{non_wifi}{wifi}");
        assert_eq!(active_wifi_identity(&current).unwrap().device, "wlan-test");
        let routes = parse_nmcli_device_detail(&current).unwrap();
        assert!(routes.ip4_address.is_empty() && routes.gateway.is_empty());
        assert_eq!(routes.dns, ["2001:db8::53"]);

        let entering = concat!(
            "GENERAL.DEVICE:wlan-next\nGENERAL.TYPE:wifi\nGENERAL.STATE:70\n",
            "GENERAL.CONNECTION:Same name profile\n",
        );
        let switching = format!("{current}{entering}");
        assert!(active_wifi_identity(&switching).is_none());
        assert_eq!(parse_nmcli_device_detail(&switching).unwrap().device, "wlan-test");

        let settled = wifi
            .replace("wlan-test", "wlan-next")
            .replace("/Devices/6", "/Devices/7")
            .replace("/ActiveConnection/9", "/ActiveConnection/10")
            .replace("53\n", "54\n");
        let disconnected = "GENERAL.DEVICE:wlan-test\nGENERAL.TYPE:wifi\nGENERAL.STATE:30\n";
        let settled = format!("{current}{disconnected}{settled}");
        assert_eq!(active_wifi_identity(&settled).unwrap().device, "wlan-next");
        assert_eq!(parse_nmcli_device_detail(&settled).unwrap().dns, ["2001:db8::54"]);
    }

    #[test]
    fn w38_dual_stack_never_turns_one_familys_observation_into_link_wide_loss() {
        let base = concat!(
            "GENERAL.DEVICE:wlan-test\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "IP4.ADDRESS[1]:192.0.2.5/24\nIP4.GATEWAY:192.0.2.1\n",
            "IP6.ADDRESS[1]:2001:db8::17/64\n",
            "IP4.DNS[1]:2001\\:db8\\:\\:99\n",
            "IP6.DNS[1]:2001\\:db8\\:\\:53\n",
            "IP6.DNS[2]:192.0.2.99\n",
        );
        for (v4, v6) in [("1", "4"), ("4", "3"), ("0", "4"), ("2", "4")] {
            let input = format!("{base}GENERAL.IP4-CONNECTIVITY:{v4}\nGENERAL.IP6-CONNECTIVITY:{v6}\n");
            let WifiLinkReadback::Full(detail) = parse_nmcli_wifi_readback(&input) else {
                panic!("known full family must survive the other family's result");
            };
            assert_eq!(detail.gateway, "192.0.2.1");
            assert_eq!(detail.dns, ["2001:db8::53"]);
        }
        let unknown = format!("{base}GENERAL.IP4-CONNECTIVITY:1 (none)\n");
        assert!(matches!(parse_nmcli_wifi_readback(&unknown), WifiLinkReadback::Associated(_)));
    }

    #[test]
    fn w52_ipv6_scope_and_same_name_replacement_never_borrow_other_family_or_port() {
        let link = concat!(
            "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/4\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
        );
        let local = format!("{link}IP6.ADDRESS[1]:fe80::17/64\nIP6.ADDRESS[2]:fd00::17/64\n\
            IP6.GATEWAY:fe80::1%wlan-fixture\nIP6.DNS[1]:fe80::53%wlan-fixture\n\
            IP6.DNS[2]:fe80::99%other-fixture\nGENERAL.IP4-CONNECTIVITY:1\nGENERAL.IP6-CONNECTIVITY:4\n");
        assert!(matches!(parse_nmcli_wifi_readback(&local), WifiLinkReadback::Associated(_)));
        let (_, detail, v6) = scoped_wifi_lease(&local).unwrap();
        assert_eq!(v6.address.unwrap().0.to_string(), "fd00::17");
        assert_eq!(v6.gateway.unwrap().to_string(), "fe80::1");
        assert_eq!(detail.dns, ["fe80::53"]);
        let global = format!("{local}IP6.ADDRESS[3]:2001:db8::17/64\n");
        assert!(matches!(parse_nmcli_wifi_readback(&global), WifiLinkReadback::Full(_)));
        assert_eq!(scoped_wifi_lease(&global).unwrap().2.address.unwrap().0.to_string(), "2001:db8::17");
        let v4 = local.replace("IP4-CONNECTIVITY:1", "IP4-CONNECTIVITY:4");
        assert!(matches!(parse_nmcli_wifi_readback(&v4), WifiLinkReadback::Full(_)));
        let bad = format!("{link}IP6.ADDRESS[1]:fe80::17%other-fixture/64\nIP6.GATEWAY:fe80::1%other-fixture\n");
        assert_eq!(scoped_wifi_lease(&bad).unwrap().2, WifiIpv6Readback::default());
        let replacement = global.replace("/Devices/4", "/Devices/5").replace("/ActiveConnection/9", "/ActiveConnection/10");
        assert!(scoped_wifi_lease(&format!("{global}{replacement}")).is_none());
        assert!(scoped_wifi_lease(&replacement).is_some());
    }

    #[test]
    fn offline_diagnostics_use_cached_inventory_and_never_keep_the_previous_lease() {
        let args = build_nmcli_wifi_scan_args(false);
        assert!(args.windows(2).any(|pair| pair == ["--rescan", "no"]));
        assert!(!args.iter().any(|arg| matches!(arg.as_str(), "up" | "connect" | "disconnect" | "delete")));
        let offline = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:30\nIP4.GATEWAY:10.0.0.1\nIP4.DNS[1]:1.1.1.1\n";
        assert_eq!(parse_nmcli_wifi_readback(offline), WifiLinkReadback::Offline);
        assert!(parse_nmcli_device_detail(offline).is_none());
        assert!(parse_nmcli_device_detail("").is_none());
    }

    #[test]
    fn portal_limited_and_dns_configuration_require_current_evidence() {
        let base = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100 (connected)\nIP4.GATEWAY:--\nIP4.ADDRESS[1]:bad/44\nIP4.DNS[1]:0.0.0.0\n";
        let read = |extra: &str| parse_nmcli_wifi_readback(&format!("{base}{extra}"));
        assert!(matches!(read(""), WifiLinkReadback::NoDnsReported(_)));
        assert!(matches!(read("GENERAL.IP4-CONNECTIVITY:1 (none)"), WifiLinkReadback::NoDnsReported(_)));
        assert!(matches!(
            read("GENERAL.IP4-CONNECTIVITY:1 (none)\nGENERAL.IP6-CONNECTIVITY:1 (none)"),
            WifiLinkReadback::NoInternet(_)
        ));
        assert!(matches!(read("GENERAL.IP4-CONNECTIVITY:2 (portal)"), WifiLinkReadback::Portal(_)));
        assert!(matches!(read("GENERAL.IP4-CONNECTIVITY:3 (limited)"), WifiLinkReadback::Limited(_)));
        assert!(matches!(read("GENERAL.IP4-CONNECTIVITY:4 (full)"), WifiLinkReadback::Full(_)));
        let WifiLinkReadback::Associated(d) = read("IP4.DNS[2]:1.1.1.1\nIP4.DNS[3]:1.1.1.1") else { panic!("missing resolver") };
        assert_eq!(d.dns, vec!["1.1.1.1"]);
        assert!(d.gateway.is_empty() && d.ip4_address.is_empty());
    }

    #[test]
    fn dns_failure_readback_needs_same_interface_activation_and_fresh_probe() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let path = "/org/freedesktop/NetworkManager/ActiveConnection/8";
        let raw = format!("GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\nGENERAL.CON-PATH:{path}\nIP4.DNS[1]:1.1.1.1\n");
        let read = |device, activation_path, at, checked| nmcli_wifi_readback_with_dns(&raw,
            Some(WifiDnsFailure { device, activation_path, observed_at: at }), checked);
        assert!(matches!(read("wlan0", path, now, now), WifiLinkReadback::DnsLookupFailed(_)));
        assert!(matches!(read("wlan1", path, now, now), WifiLinkReadback::Associated(_)));
        assert!(matches!(read("wlan0", "/org/freedesktop/NetworkManager/ActiveConnection/7", now, now), WifiLinkReadback::Associated(_)));
        assert!(matches!(read("wlan0", path, now, now + Duration::from_secs(2)), WifiLinkReadback::Associated(_)));
        assert!(matches!(read("wlan0", path, now + Duration::from_secs(1), now), WifiLinkReadback::Associated(_)));
    }

    #[test]
    fn extract_nmcli_added_uuid_handles_real_stdout_parenthesized_ssids_and_bare_uuids() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";

        // Real NetworkManager `nmcli connection add` output.
        assert_eq!(
            extract_nmcli_added_uuid(&format!(
                "Connection 'HomeWiFi' ({uuid}) successfully added.\n"
            )),
            Some(uuid.to_owned())
        );

        // Parenthesized SSIDs, including hex-hyphen lookalikes like `Cafe (a-b)`, must never hijack extraction.
        assert_eq!(
            extract_nmcli_added_uuid(&format!(
                "Connection 'Cafe (Guest)' ({uuid}) successfully added."
            )),
            Some(uuid.to_owned())
        );
        assert_eq!(
            extract_nmcli_added_uuid(&format!(
                "Connection 'Cafe (a-b)' ({uuid}) successfully added."
            )),
            Some(uuid.to_owned())
        );
        assert_eq!(
            extract_nmcli_added_uuid(&format!(
                "Connection 'O'Brien (a-b)' ({uuid}) successfully added."
            )),
            Some(uuid.to_owned())
        );

        // Bare trimmed UUID line (minimal fixture compatibility).
        assert_eq!(
            extract_nmcli_added_uuid(&format!("  {uuid}  \n")),
            Some(uuid.to_owned())
        );

        // Malformed, error-only, or empty outputs must return None (never match SSID parens).
        assert_eq!(extract_nmcli_added_uuid(""), None);
        assert_eq!(extract_nmcli_added_uuid("   \n  "), None);
        assert_eq!(
            extract_nmcli_added_uuid("Error: Connection 'Cafe (a-b)' could not be added."),
            None
        );
        assert_eq!(
            extract_nmcli_added_uuid("Connection 'HomeWiFi' (not-a-uuid!) successfully added."),
            None
        );
    }
}


#[cfg(test)]
mod w41_nm_readback_tests {
    use super::*;

    #[test]
    fn m48a_route_timeout_and_same_name_interface_replacement_show_only_current_readback() {
        use default_network_details::{self, Wifi};
        use std::time::{Duration, Instant};

        const OLD: &str = concat!(
            "GENERAL.DEVICE:fixture-old\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/7\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
            "GENERAL.CONNECTION:Same display name\n",
            "IP4.ADDRESS[1]:192.0.2.14/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n",
        );
        const WIRED: &str = concat!(
            "GENERAL.DEVICE:fixture-wired\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100\n",
            "IP4.ADDRESS[1]:203.0.113.14/24\nIP4.DNS[1]:203.0.113.53\n",
        );
        let initial = Instant::now();
        let reopened = initial + Duration::from_millis(2);
        let prior = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/11".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/12".into()),
            ip6: None,
            default4: true,
            default6: false,
            connectivity: [Some(4), None],
        };
        let next = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/20".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/22".into()),
            ..prior.clone()
        };
        let fixture_ap = || Some(WifiBroadcast { ssid: "Same SSID".into(), signal: Some(45) });
        let (old_id, old_detail, old_ipv6) = scoped_wifi_lease(OLD).expect("initial lease");
        let current = prior.finish(old_detail, old_ipv6, HttpProxyState::Unknown, fixture_ap());
        let current = (current, initial + Duration::from_millis(1));
        let late_equal = (current.0.clone(), reopened);
        let render = |receipt, opened, visible| {
            let group = ScopedWifiReadback::for_visit(receipt, opened);
            let (readout, admitted) = default_network_details::project_bound(visible, false, group);
            (readout.detail_value(), admitted.is_some())
        };
        let (display, admitted) = render(Some(&current), initial, Wifi::Connected);
        assert!(admitted && display.contains("Same SSID") && display.contains("192.0.2.53"));

        let switching = format!("{OLD}{WIRED}GENERAL.DEVICE:fixture-new\nGENERAL.TYPE:wifi\nGENERAL.STATE:70\n");
        assert!(scoped_wifi_lease(&switching).is_none(), "no old readback during a competing transition");
        let disconnected = format!("{WIRED}GENERAL.DEVICE:fixture-old\nGENERAL.TYPE:wifi\nGENERAL.STATE:30\n");
        assert_eq!(parse_nmcli_wifi_readback(&disconnected), WifiLinkReadback::Offline);
        assert!(scoped_wifi_lease(&disconnected).is_none());
        for (receipt, link) in [
            (None, Wifi::Unknown), // Missing current observation (e.g. timed-out read).
            (Some(&current), Wifi::Disconnected),
            (Some(&current), Wifi::Connected),
            (Some(&late_equal), Wifi::Connected),
        ] {
            let (display, admitted) = render(receipt, reopened, link);
            assert!(!admitted && !display.contains("Same SSID") && !display.contains("192.0.2."));
        }

        let new = OLD.replace("fixture-old", "fixture-new")
            .replace("/Devices/7", "/Devices/8")
            .replace("/ActiveConnection/9", "/ActiveConnection/10")
            .replace("192.0.2.", "198.51.100.");
        let settled = format!("{disconnected}{new}");
        let (new_id, detail, ipv6) = scoped_wifi_lease(&settled).expect("fresh replacement");
        assert_ne!(new_id, old_id);
        assert!(!prior.same_routes(&next));
        let restored = next.finish(detail.clone(), ipv6.clone(), HttpProxyState::Unknown, fixture_ap());
        assert!(next.same_lease_payload(&restored, detail, ipv6));
        let restored = (restored, reopened + Duration::from_millis(1));
        let (display, admitted) = render(Some(&restored), reopened, Wifi::Connected);
        assert!(admitted && display.contains("Same SSID") && display.contains("198.51.100.53"));
        assert!(display.contains("198.51.100.14/24") && display.contains("198.51.100.1"));
        assert!(!display.contains("192.0.2.") && !display.contains("203.0.113."));
    }
    #[test]
    fn w52_m27e_same_name_access_point_change_breaks_the_route_bracket() {
        let online = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/15".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/21".into()),
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/31".into()),
            default4: true,
            default6: true,
            connectivity: [Some(4), Some(4)],
        };
        let offline = WifiRouteWitness { ap: None, ..online.clone() };
        let replacement = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/16".into()),
            ..online.clone()
        };
        let ipv4 = WifiConnectionDetail { ip4_address: "198.51.100.10/24".into(), ..Default::default() };
        let ipv6 = WifiIpv6Readback::default();
        for closing in [&offline, &replacement] {
            assert!(!online.same_routes(closing));
            assert_eq!(online.stable_reachability(closing, &ipv4, &ipv6), WifiReachability::Unknown);
        }
        assert!(!offline.same_routes(&replacement));
        assert!(replacement.same_routes(&replacement));
        assert_eq!(replacement.stable_reachability(&replacement, &ipv4, &ipv6), WifiReachability::Full);
        let group = replacement.finish(ipv4, ipv6, HttpProxyState::Unknown,
            Some(WifiBroadcast { ssid: "Same fixture SSID".into(), signal: Some(26) }));
        assert_eq!(group.ap.unwrap().ssid, "Same fixture SSID");
        assert_eq!(group.network.detail.ip4_address, "198.51.100.10/24");
    }

    #[test]
    fn broadcast_and_object_properties_fail_closed_without_substitution() {
        let ap = decode_wifi_broadcast("ay 4 32 195 169 32", Some("y 75")).unwrap();
        assert_eq!(ap.ssid.as_bytes(), &[32, 195, 169, 32]);
        assert_eq!(ap.signal, Some(75));
        assert_eq!(decode_wifi_broadcast("ay 1 65", Some("y 101")).unwrap().signal, None);
        for malformed in ["ay 0", "ay 2 65", "ay 1 65 66", "ay 1 255", "ay 1 0", "s \"Alias\""] {
            assert!(decode_wifi_broadcast(malformed, Some("y 86")).is_none(), "{malformed}");
        }
        let prefix = "/org/freedesktop/NetworkManager/AccessPoint/";
        assert_eq!(decode_nm_object("o \"/\"", prefix), Some(None));
        assert_eq!(decode_nm_object("o \"/org/freedesktop/NetworkManager/AccessPoint/4\"", prefix),
            Some(Some("/org/freedesktop/NetworkManager/AccessPoint/4")));
        assert!(decode_nm_object("s \"/org/freedesktop/NetworkManager/AccessPoint/4\"", prefix).is_none());
        assert!(decode_nm_object("o \"/org/freedesktop/NetworkManager/Devices/4\"", prefix).is_none());
    }
}

#[cfg(test)]
mod m56c_wifi_latest_tests {
    use super::*;
    use default_network_details::{Wifi, project_bound};
    use std::time::{Duration, Instant};

    #[test]
    fn m56c_wired_default_and_same_name_reconnect_keep_current_signal_and_diagnosis_separate() {
        const ACT: &str = "/org/freedesktop/NetworkManager/ActiveConnection/";
        const DEVICE: &str = "wlan-fixture";
        const WIFI: &str = concat!(
            "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/7\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/10\n",
            "GENERAL.CONNECTION:Same profile\n",
            "IP4.ADDRESS[1]:192.0.2.27/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n",
        );
        const WIRED: &str = concat!(
            "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/3\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/3\n",
            "IP4.ADDRESS[1]:203.0.113.8/24\nIP4.GATEWAY:203.0.113.1\n",
        );
        let old_raw = format!("{WIRED}{WIFI}");
        let new_raw = format!(
            "{WIRED}{}GENERAL.IP4-CONNECTIVITY:4\n",
            WIFI.replace("ActiveConnection/10", "ActiveConnection/11")
                .replace("192.0.2.", "198.51.100.")
        );
        let start = Instant::now();
        let reconnect = start + Duration::from_millis(5);
        let observed = reconnect + Duration::from_millis(1);
        let old_path = format!("{ACT}10");
        let new_path = format!("{ACT}11");
        let protocol = |raw, activation, at, now| {
            nmcli_wifi_readback_with_dns(
                raw,
                Some(WifiDnsFailure {
                    device: DEVICE,
                    activation_path: activation,
                    observed_at: at,
                }),
                now,
            )
        };

        // The previous lookup was a real scoped negative, and remains recent
        // in wall time when it arrives after the same-name reconnect.
        assert!(matches!(
            protocol(&old_raw, &old_path, start, observed),
            WifiLinkReadback::DnsLookupFailed(_)
        ));
        assert!(matches!(
            protocol(&new_raw, &old_path, start, observed),
            WifiLinkReadback::Full(_)
        ));
        assert!(matches!(
            protocol(&new_raw, &new_path, start, start + Duration::from_secs(2)),
            WifiLinkReadback::Full(_)
        ));

        let (old_id, old_detail, old_v6) = scoped_wifi_lease(&old_raw).unwrap();
        let (new_id, new_detail, new_v6) = scoped_wifi_lease(&new_raw).unwrap();
        assert_eq!(old_id.device, new_id.device);
        assert_ne!(old_id, new_id);
        let ap = |strength| decode_wifi_broadcast("ay 7 70 105 120 116 117 114 101", strength);
        let previous = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/10".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
            ip6: None,
            default4: true,
            default6: false,
            connectivity: [None; 2],
        };
        let old = (
            previous.finish(
                old_detail,
                old_v6,
                HttpProxyState::Unknown,
                ap(Some("y 83")),
            ),
            start,
        );
        let admitted = project_bound(Wifi::Connected, false, Some(&old.0))
            .1
            .unwrap();
        assert_eq!(admitted.ap.as_ref().unwrap().signal, Some(83));

        // While the old diagnostics arrive with no current scoped receipt,
        // report the live link as associated but don't borrow old AP quality.
        let (gap, admitted) = project_bound(
            Wifi::Connected,
            false,
            ScopedWifiReadback::for_visit(Some(&old), reconnect),
        );
        assert_eq!(
            (gap.link, gap.ssid, gap.reachability),
            (Wifi::Connected, None, WifiReachability::Unknown)
        );
        assert!(admitted.is_none());
        let actual_disconnect = WIFI.replace("GENERAL.STATE:100", "GENERAL.STATE:30");
        assert_eq!(
            parse_nmcli_wifi_readback(&format!("{WIRED}{actual_disconnect}")),
            WifiLinkReadback::Offline
        );

        let current = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/11".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/11".into()),
            connectivity: [Some(4), None],
            ..previous
        };
        for (strength, expected) in [(Some("y 0"), Some(0)), (Some("y 101"), None), (None, None)] {
            let mut group = current.finish(
                new_detail.clone(),
                new_v6.clone(),
                HttpProxyState::NotConfigured,
                ap(strength),
            );
            group.reachability =
                current.stable_reachability(&current, &group.network.detail, &group.ipv6);
            let receipt = (group, observed);
            let new_group = ScopedWifiReadback::for_visit(Some(&receipt), reconnect);
            // The same Wi-Fi readback remains usable as the system's default
            // IPv4 route moves to wired, goes unknown, and returns to Wi-Fi.
            for (default, gateway) in [
                ((Some("eth-fixture"), false), None),
                ((None, true), None),
                ((None, false), Some("198.51.100.1")),
                ((Some(DEVICE), false), Some("198.51.100.1")),
            ] {
                let (mut row, accepted) = project_bound(Wifi::Connected, false, new_group);
                row.settle_default_interfaces([default, (None, false)]);
                assert_eq!(
                    (row.link, row.ssid, row.reachability),
                    (Wifi::Connected, Some("Fixture"), WifiReachability::Full)
                );
                assert_eq!(row.gateway, gateway);
                assert_eq!(row.dns, ["198.51.100.53"]);
                assert_eq!(accepted.unwrap().ap.as_ref().unwrap().signal, expected);
                let value = row.detail_value();
                assert!(value.contains("198.51.100.27/24"));
                assert!(!value.contains("192.0.2.") && !value.contains("203.0.113."));
            }
        }
    }
}
