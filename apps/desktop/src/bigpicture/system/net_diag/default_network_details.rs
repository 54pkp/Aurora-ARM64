//! Pure projection of the AuroraDefault Internet root's Wi-Fi details.
//! A NetworkManager profile label does not identify the broadcast SSID.

use super::WifiConnectionDetail;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use crate::bigpicture::system::telemetry::Wifi;

// Native tests receive already-published link observations. They do not
// compile the ARM-only workers, probe real devices, or imitate a hardware read.
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wifi {
    Unknown, Connected, Disconnected, Connecting, Blocked, Unavailable,
}
use std::net::{IpAddr, Ipv4Addr};

/// Real association/lease provenance from a producer that observed the
/// interface and retired every old receipt on disconnect/replace/reconnect.
/// This is not a refresh counter, SSID, NetworkManager profile, or UUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Association<'a> {
    pub(crate) device: &'a str,
    pub(crate) generation: u64,
}

pub(crate) struct CachedRoutes<'a> {
    pub(crate) association: Option<Association<'a>>,
    pub(crate) detail: &'a WifiConnectionDetail,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RootWifiReadout<'a> {
    pub(crate) link: Wifi,
    pub(crate) ssid: Option<&'a str>,
    pub(crate) ipv4: Option<&'a str>,
    pub(crate) gateway: Option<&'a str>,
    pub(crate) dns: Vec<&'a str>,
}

impl RootWifiReadout<'_> {
    pub(crate) fn detail_value(&self) -> String {
        let unknown = i18n::t!("Unknown");
        if self.link != Wifi::Connected {
            return unknown.to_owned();
        }
        let name = self.ssid.map(str::to_owned).unwrap_or_else(|| format!("SSID {unknown}"));
        let ipv4 = self.ipv4.unwrap_or(unknown);
        let gateway = self.gateway.unwrap_or(unknown);
        let dns = if self.dns.is_empty() { unknown.to_owned() } else { self.dns.join(", ") };
        format!("{name} · IP {ipv4} · GW {gateway} · DNS {dns}")
    }
}

fn known(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value != "--" && !value.chars().any(char::is_control)).then_some(value)
}

fn ipv4(value: &str, allow_cidr: bool) -> Option<&str> {
    let text = known(value)?;
    let literal = if let Some((ip, prefix)) = text.split_once('/') {
        if !allow_cidr || prefix.parse::<u8>().ok()? > 32 {
            return None;
        }
        ip
    } else {
        text
    };
    let ip = literal.parse::<Ipv4Addr>().ok()?;
    (!ip.is_unspecified()).then_some(text)
}

pub(crate) fn project<'a>(
    link: Wifi,
    observed_ssid: Option<&'a str>,
    unsettled: bool,
    current: Option<Association<'a>>,
    cached: Option<CachedRoutes<'a>>,
) -> RootWifiReadout<'a> {
    let active = link == Wifi::Connected && !unsettled;
    let ssid = active.then(|| observed_ssid.and_then(known)).flatten();
    // Current SystemMonitor Controls publishes no association or lease
    // receipt. Its callers pass None, so those addresses fail closed even
    // when a fresh worker reply and AP display name appear to match.
    let details = cached
        .filter(|data| active && current.is_some() && data.association == current
            && current.is_some_and(|identity| identity.device == data.detail.device.as_str()))
        .map(|data| data.detail);
    let dns = details.into_iter().flat_map(|data| &data.dns)
        .filter_map(|value| {
            let text = known(value)?;
            let ip = text.parse::<IpAddr>().ok()?;
            (!ip.is_unspecified()).then_some(text)
        }).take(8).collect();
    RootWifiReadout {
        link,
        ssid,
        ipv4: details.and_then(|data| ipv4(&data.ip4_address, true)),
        gateway: details.and_then(|data| ipv4(&data.gateway, false)),
        dns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::parse_nmcli_device_detail;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn aurora_default_network_arm_source_parser_keeps_wired_separate() {
        use crate::bigpicture::system::telemetry::resolve_wifi;
        for status in ["wifi:disconnected\nethernet:connected", "wifi:disconnected\nethernet:unavailable"] {
            let (link, details) = resolve_wifi(Some(status), None, Some("yes:Guest Air:91"));
            assert_eq!(link, Wifi::Disconnected);
            assert_eq!(details.ssid, None);
        }
        let (link, _) = resolve_wifi(Some("ethernet:connected"), None, None);
        assert_eq!(link, Wifi::Unknown);
        let (link, details) = resolve_wifi(Some("wifi:connected\nethernet:connected"), None, Some("yes:Guest Air:91"));
        assert_eq!(link, Wifi::Connected);
        assert_eq!(details.ssid.as_deref(), Some("Guest Air"));
    }

    fn worker() -> WifiConnectionDetail {
        parse_nmcli_device_detail(concat!(
            "GENERAL.DEVICE:wlan-test\n", "GENERAL.TYPE:wifi\n",
            "GENERAL.STATE:100 (connected)\n", "GENERAL.CONNECTION:Meeting Room Profile\n",
            "IP4.ADDRESS[1]:192.0.2.10/24\n", "IP4.GATEWAY:192.0.2.1\n",
            "IP4.DNS[1]:192.0.2.53\n",
        )).unwrap()
    }

    fn association(generation: u64) -> Association<'static> {
        Association { device: "wlan-test", generation }
    }

    #[test]
    fn aurora_default_network_drops_old_wireless_payload_on_disconnect_independent_of_wired() {
        let old = worker();
        let projected = project(Wifi::Disconnected, Some("Guest Air"), false, Some(association(5)),
            Some(CachedRoutes { association: Some(association(5)), detail: &old }));
        assert_eq!(projected.link, Wifi::Disconnected);
        assert_eq!((projected.ssid, projected.ipv4, projected.gateway), (None, None, None));
        assert!(projected.dns.is_empty());
        assert_eq!(projected.detail_value(), i18n::t!("Unknown"));
        // A non-Wi-Fi observation supplies no evidence for this Wi-Fi projection.
        assert_eq!(project(Wifi::Unknown, None, false, None,
            Some(CachedRoutes { association: None, detail: &old })).link, Wifi::Unknown);
    }

    #[test]
    fn aurora_default_network_rejects_same_ssid_from_previous_generation_and_unstamped_cache() {
        let old = worker();
        for provenance in [None, Some(association(5)), Some(Association { device: "other-device", generation: 6 })] {
            let projected = project(Wifi::Connected, Some("Guest Air"), false, Some(association(6)),
                Some(CachedRoutes { association: provenance, detail: &old }));
            assert_eq!(projected.ssid, Some("Guest Air"));
            assert_eq!((projected.ipv4, projected.gateway), (None, None));
            assert!(projected.dns.is_empty());
        }
        let unsettled = project(Wifi::Connected, Some("Guest Air"), true, Some(association(6)),
            Some(CachedRoutes { association: Some(association(6)), detail: &old }));
        assert_eq!((unsettled.ssid, unsettled.ipv4, unsettled.gateway), (None, None, None));
        assert!(unsettled.dns.is_empty());
        let verified = project(Wifi::Connected, Some("Guest Air"), false, Some(association(6)),
            Some(CachedRoutes { association: Some(association(6)), detail: &old }));
        assert_eq!(verified.ipv4, Some("192.0.2.10/24"));
        assert_eq!(verified.gateway, Some("192.0.2.1"));
        assert_eq!(verified.dns, ["192.0.2.53"]);
    }

    #[test]
    fn aurora_default_network_uses_broadcast_ssid_and_never_a_profile_display_name() {
        let report = worker();
        // Prove the existing parser actually supplied the misleading field.
        assert_eq!(report.ssid, "Meeting Room Profile");
        let projected = project(Wifi::Connected, Some("Guest Air"), false, None,
            Some(CachedRoutes { association: None, detail: &report }));
        assert_eq!(projected.ssid, Some("Guest Air"));
        assert!(!projected.detail_value().contains("Meeting Room Profile"));
        let projected = project(Wifi::Connected, None, false, None,
            Some(CachedRoutes { association: None, detail: &report }));
        assert_eq!(projected.link, Wifi::Connected);
        assert_eq!(projected.ssid, None);
        let unknown = i18n::t!("Unknown");
        assert!(projected.detail_value().starts_with(&format!("SSID {unknown} · ")));
    }

    #[test]
    fn aurora_default_network_keeps_verified_name_and_explicit_unknown_addresses_without_receipt() {
        let stale = worker();
        let projected = project(Wifi::Connected, Some("Guest Air"), false, None,
            Some(CachedRoutes { association: None, detail: &stale }));
        assert_eq!(projected.link, Wifi::Connected);
        let unknown = i18n::t!("Unknown");
        assert_eq!(projected.detail_value(), format!("Guest Air · IP {unknown} · GW {unknown} · DNS {unknown}"));
    }
}
