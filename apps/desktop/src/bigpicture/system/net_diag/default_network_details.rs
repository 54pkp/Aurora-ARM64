//! Pure projection of the AuroraDefault Internet root's Wi-Fi details.
//! A NetworkManager profile label does not identify the broadcast SSID.

use super::{HttpProxyState, ScopedWifiReadback, WifiConnectionDetail, WifiLinkRates, WifiReachability};
#[cfg(test)]
use super::WifiNetworkDetails;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use crate::bigpicture::system::telemetry::Wifi;

// Native tests receive already-published link observations. They do not
// compile the ARM-only workers, probe real devices, or imitate a hardware read.
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wifi {
    Unknown, Connected, Disconnected, Connecting, Blocked, Unavailable,
}
use std::net::{IpAddr, Ipv6Addr};

/// A peer address taken only from the witnessed NetworkManager AP or an
/// exact kernel station header. Not a profile name or scanned SSID.
pub(in crate::bigpicture::system) fn station_peer(value: &str) -> Option<&str> {
    if value.len() != 17 {
        return None;
    }
    let mut bytes = value.split(':').map(|pair| {
        (pair.len() == 2 && pair.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| u8::from_str_radix(pair, 16).ok()).flatten()
    });
    let first = bytes.next()??;
    if first & 1 != 0 {
        return None; // no multicast or broadcast station
    }
    let mut nonzero = first != 0;
    for _ in 1..6 {
        nonzero |= bytes.next()?? != 0;
    }
    (nonzero && bytes.next().is_none()).then_some(value)
}

fn station_rate(value: &str) -> Option<u64> {
    let mut fields = value.split_ascii_whitespace();
    let number = fields.next()?;
    if fields.next()? != "MBit/s" {
        return None;
    }
    // iw may append modulation/channel-width metadata. Parse only the
    // defined decimal rate prefix; no float rounding, sign or exponent.
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (fraction.is_empty() && number.contains('.'))
    {
        return None;
    }
    let kbps = whole.parse::<u64>().ok()?.checked_mul(1_000)?;
    let fraction = fraction.bytes().fold(0, |n, byte| n * 10 + u64::from(byte - b'0'))
        * 10_u64.pow(3 - fraction.len() as u32);
    let rate = kbps.checked_add(fraction)?;
    (rate > 0 && rate <= u64::from(u32::MAX)).then_some(rate)
}

/// Decode exactly one physical local station. Never pick the first record
/// of a dump, stitch directions from different peers or aggregate MLO links.
/// A duplicate/malformed direction retires just that direction.
pub(in crate::bigpicture::system) fn parse_station_rates(raw: &str, device: &str, peer: &str) -> Option<WifiLinkRates> {
    let mut lines = raw.lines();
    let mut header = lines.next()?.split_ascii_whitespace();
    if header.next()? != "Station" || !station_peer(header.next()?)?.eq_ignore_ascii_case(peer)
        || header.next()? != "(on" || header.next()?.strip_suffix(')')? != device
        || header.next().is_some()
    {
        return None;
    }
    let mut rates = [None; 2];
    let mut seen = [false; 2];
    for line in lines {
        let text = line.trim_start();
        let first = text.split_ascii_whitespace().next().unwrap_or_default();
        if first.eq_ignore_ascii_case("Station") || first.eq_ignore_ascii_case("link") {
            return None;
        }
        let (index, value) = if let Some(value) = text.strip_prefix("tx bitrate:") {
            (0, value)
        } else if let Some(value) = text.strip_prefix("rx bitrate:") {
            (1, value)
        } else {
            continue;
        };
        // The top-level iw attributes use one tab. A nested rate can be a
        // per-link MLO attribute; never publish its neighbour's aggregate.
        if line.strip_prefix('\t') != Some(text) {
            return None;
        }
        rates[index] = if seen[index] { None } else { station_rate(value) };
        seen[index] = true;
    }
    let [tx_kbps, rx_kbps] = rates;
    (tx_kbps.is_some() || rx_kbps.is_some()).then_some(WifiLinkRates { tx_kbps, rx_kbps })
}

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
    pub(crate) no_dns_reported: bool,
    ipv6: Option<String>,
    gateway6: Option<String>,
    device: Option<&'a str>,
    pub(crate) reachability: WifiReachability,
    proxy_mode: Option<HttpProxyState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProxyKind { Http, Https, Socks, Other }

/// Inventory only the inherited proxy configuration, not whether a given host
/// uses it (NO_PROXY, explicit client overrides and PAC can differ). Return a
/// closed enum: names, credentials, paths and query strings never reach the UI.
fn configured_proxy(mut lookup: impl FnMut(&str) -> Option<String>) -> Option<ProxyKind> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        let Some(raw) = lookup(key) else { continue };
        let raw = raw.trim();
        if raw.is_empty() { continue; }
        let Some((scheme, _)) = raw.split_once("://") else { return Some(ProxyKind::Other); };
        return Some(match scheme.to_ascii_lowercase().as_str() {
            "http" => ProxyKind::Http,
            "https" => ProxyKind::Https,
            "socks" | "socks4" | "socks4a" | "socks5" | "socks5h" => ProxyKind::Socks,
            _ => ProxyKind::Other,
        });
    }
    None
}

fn append_proxy_hint(link: String, proxy: Option<ProxyKind>) -> String {
    let Some(kind) = proxy else { return link };
    let scheme = match kind {
        ProxyKind::Http => "HTTP",
        ProxyKind::Https => "HTTPS",
        ProxyKind::Socks => "SOCKS",
        ProxyKind::Other => i18n::t!("Unknown"),
    };
    format!("{link} · {}: {scheme}", i18n::t!("Configured proxy"))
}

/// The OS boundary is injected for unit tests; fixture-only tests must never
/// depend on or read the actual account's proxy settings.
pub(crate) fn with_system_proxy_hint(link: String) -> String {
    #[cfg(not(test))]
    let proxy = configured_proxy(|key| std::env::var(key).ok());
    #[cfg(test)]
    let proxy = None;
    append_proxy_hint(link, proxy)
}

/// Closed label mapping for the currently scoped Wi-Fi profile's `proxy.method`.
/// Distinct from inherited process environment proxy hints (`with_system_proxy_hint`);
/// raw URLs, hostnames, PAC paths and credentials never cross this boundary.
pub(crate) fn scoped_proxy_mode_label(mode: HttpProxyState) -> &'static str {
    match mode {
        HttpProxyState::NotConfigured => i18n::t!("None"),
        HttpProxyState::Automatic => i18n::t!("Automatic"),
        HttpProxyState::Unknown => i18n::t!("Unknown"),
    }
}

pub(crate) fn wifi_reachability_label(value: WifiReachability) -> &'static str {
    match value {
        WifiReachability::Unknown => i18n::t!("Unknown"),
        WifiReachability::NoInternet => i18n::t!("No Internet access"),
        WifiReachability::Portal => i18n::t!("Captive portal"),
        WifiReachability::Limited => i18n::t!("Limited Internet access"),
        WifiReachability::Full => i18n::t!("Connected"),
    }
}

impl RootWifiReadout<'_> {
    /// Current scoped Wi-Fi profile proxy mode only; never falls back to
    /// inherited environment proxy hints or a disconnected/retired receipt.
    pub(crate) fn scoped_wifi_proxy_mode(&self) -> HttpProxyState {
        if self.link == Wifi::Connected {
            self.proxy_mode.unwrap_or(HttpProxyState::Unknown)
        } else {
            HttpProxyState::Unknown
        }
    }

    /// Reconcile only the gateway fields against the existing independent
    /// per-family default-interface observation. The authenticated local
    /// address, DNS lease, broadcast and Internet reachability are distinct.
    pub(crate) fn settle_default_interfaces(&mut self, defaults: [(Option<&str>, bool); 2]) {
        if super::default_route_conflicts(self.device, defaults[0]) {
            self.gateway = None;
        }
        if super::default_route_conflicts(self.device, defaults[1]) {
            self.gateway6 = None;
        }
    }

    pub(crate) fn detail_value(&self) -> String {
        let unknown = i18n::t!("Unknown");
        let link = if self.link == Wifi::Connected {
            let name = self.ssid.map(str::to_owned).unwrap_or_else(|| format!("SSID {unknown}"));
            let ipv4 = self.ipv4.unwrap_or(unknown);
            let gateway = self.gateway.unwrap_or(unknown);
            // Format scoped IPv6 DNS in this root view; preserve the raw cache
            // for the Steam Details projection, which applies its own scope.
            let dns: Vec<_> = self.dns.iter().filter_map(|value| match value.parse::<IpAddr>().ok()? {
                IpAddr::V6(ip) => scoped_ipv6(ip, self.device),
                IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip.to_string()),
                _ => None,
            }).collect();
            let dns = if dns.is_empty() {
                if self.no_dns_reported { i18n::t!("Not reported") } else { unknown }.to_owned()
            } else { dns.join(", ") };
            if self.ipv6.is_some() || self.gateway6.is_some() {
                let ipv6 = self.ipv6.as_deref().unwrap_or(unknown);
                let gateway6 = self.gateway6.as_deref().unwrap_or(unknown);
                format!("{name} · IPv4 {ipv4} · IPv4 GW {gateway} · IPv6 {ipv6} · IPv6 GW {gateway6} · DNS {dns}")
            } else {
                format!("{name} · IP {ipv4} · GW {gateway} · DNS {dns}")
            }
        } else {
            unknown.to_owned()
        };
        // The scoped receipt can report only the profile policy, not the
        // application's routing. Do not confuse inherited proxy hints with it.
        match (self.link, self.proxy_mode) {
            (Wifi::Connected, Some(mode)) => {
                let configured = scoped_proxy_mode_label(mode);
                format!("{link} · {}: {configured}", i18n::t!("Configured proxy"))
            }
            (_, Some(_)) => link,
            (_, None) => with_system_proxy_hint(link),
        }
    }
}

fn known(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value != "--" && !value.chars().any(char::is_control)).then_some(value)
}

// SSIDs are exact broadcast bytes, not labels or trimmed status text.
// Reject absent/sentinel/invalid values, but retain intentional edge spaces
// (and the byte limit) of an otherwise valid broadcast name.
fn broadcast_name(value:&str)->Option<&str>{
    let text=value.trim();
    (!text.is_empty()&&text!="--"&&super::validate_wifi_ssid(value).is_ok()).then_some(value)
}

fn ipv4(value: &str, allow_cidr: bool) -> Option<&str> {
    let text = known(value)?;
    if !allow_cidr && text.contains('/') {
        return None;
    }
    super::ipv4_host_rank(text)?;
    Some(text)
}

// Only a current, scoped Wi-Fi readback may supply IPv6. In particular a
// link-local address without its owning interface is not an address to display.
fn scoped_ipv6(ip: Ipv6Addr, device: Option<&str>) -> Option<String> {
    super::ipv6_scope_rank(ip)?;
    if ip.is_unicast_link_local() {
        let device = device.filter(|name| super::is_valid_net_device(name))?;
        Some(format!("{ip}%{device}"))
    } else {
        Some(ip.to_string())
    }
}

pub(crate) fn project<'a>(
    link: Wifi,
    observed_ssid: Option<&'a str>,
    unsettled: bool,
    current: Option<Association<'a>>,
    cached: Option<CachedRoutes<'a>>,
) -> RootWifiReadout<'a> {
    let details = cached
        .filter(|data| data.association == current
            && current.is_some_and(|identity|identity.generation!=0
                &&super::is_valid_net_device(identity.device)
                &&identity.device == data.detail.device.as_str()))
        .map(|data| data.detail);
    project_readback(link, observed_ssid.and_then(broadcast_name), unsettled, details, None)
}

/// Compatibility fixture for an anonymous route-only sample.
/// Its worker already bracketed the route and non-secret mode with the same
/// NetworkManager service, interface object and active connection. The UI still
/// suppresses the entire receipt whenever its current link is busy or unknown.
/// This receipt has no broadcast AP id, SSID or RSSI; the independently
/// published health label cannot name these scoped route fields.
#[cfg(test)]
fn project_scoped<'a>(
    link: Wifi,
    observed_ssid: Option<&'a str>,
    unsettled: bool,
    observed: Option<&'a WifiNetworkDetails>,
) -> RootWifiReadout<'a> {
    // With a route receipt, keep the route usable as an anonymous Wi-Fi
    // observation. Do not compare two copies of the health label to simulate
    // an activation/AP match (also fails for two APs broadcasting one name).
    let label = if observed.is_some() { None } else { observed_ssid.and_then(broadcast_name) };
    project_readback(link, label, unsettled,
        observed.map(|sample| &sample.detail),
        Some(observed.map_or(HttpProxyState::Unknown, |sample| sample.proxy)))
}

/// Default Network Details accepts a single, already freshness-gated group.
/// Membership admits IPv6, signal and bitrate alongside the legacy IPv4
/// projection: a rejected group cannot leak its other fields to the caller.
pub(crate) fn project_bound(
    link: Wifi,
    unsettled: bool,
    observed: Option<&ScopedWifiReadback>,
) -> (RootWifiReadout<'_>, Option<&ScopedWifiReadback>) {
    let observed = observed.filter(|group| {
        visible_link(link, unsettled) == Wifi::Connected
            && super::is_valid_net_device(&group.network.detail.device)
    });
    // The AP object supplies broadcast bytes, not nmcli's display sentinel.
    // Preserve a legitimate "--" SSID while still rejecting invalid names.
    let ssid = observed.and_then(|group| group.ap.as_ref()).map(|ap| ap.ssid.as_str())
        .filter(|name| !name.trim().is_empty() && super::validate_wifi_ssid(name).is_ok());
    let mut readout = project_readback(
        link,
        ssid,
        unsettled,
        observed.map(|group| &group.network.detail),
        Some(observed.map_or(HttpProxyState::Unknown, |group| group.network.proxy)),
    );
    // Only the admitted, exact group provides reachability. Old routes,
    // SSID, device health and the Steam connection supply no substitute.
    if let Some(group) = observed {
        let device = Some(group.network.detail.device.as_str());
        readout.ipv6 = group.ipv6.address
            .filter(|&(_, bits)| bits <= 128)
            .and_then(|(ip, bits)| scoped_ipv6(ip, device).map(|text| format!("{text}/{bits}")));
        readout.gateway6 = group.ipv6.gateway.and_then(|ip| scoped_ipv6(ip, device));
    }
    readout.reachability = observed.map_or(WifiReachability::Unknown, admitted_reachability);
    (readout, observed)
}

// A coherent group can prove local connectivity without Internet access.
// Reject contradictory positive readbacks, not a valid IPv6-only group.
fn admitted_reachability(group: &ScopedWifiReadback) -> WifiReachability {
    let v4 = super::ipv4_host_rank(&group.network.detail.ip4_address);
    let v6 = group.ipv6.address
        .filter(|&(_, bits)| bits <= 128)
        .and_then(|(ip, _)| super::ipv6_scope_rank(ip));
    match group.reachability {
        WifiReachability::Full if v4 != Some(1) && v6 != Some(2) => WifiReachability::Unknown,
        WifiReachability::Portal | WifiReachability::Limited if v4.is_none() && v6.is_none() =>
            WifiReachability::Unknown,
        reachability => reachability,
    }
}

/// When the producer withdraws its current association evidence, neither a
/// previously connected link nor an old connecting animation may survive.
/// Keep explicit non-operating states distinct; a caller can still present
/// the independently known current user operation as "Wi-Fi operation pending".
fn visible_link(link: Wifi, unsettled: bool) -> Wifi {
    match (link, unsettled) {
        (Wifi::Connected | Wifi::Disconnected | Wifi::Connecting, true) => Wifi::Unknown,
        (link, _) => link,
    }
}

/// The same published Wi-Fi fact feeds the native header and Details.
/// An in-flight write or unavailable producer invalidates past radio states;
/// otherwise keep explicit Off/Unavailable evidence if the radio is blocked.
pub(crate) fn published_link(link: Wifi, withdrawn: bool, radio_inhibited: bool) -> Wifi {
    if withdrawn { Wifi::Unknown } else { visible_link(link, radio_inhibited) }
}

fn project_readback<'a>(
    link: Wifi,
    observed_ssid: Option<&'a str>,
    unsettled: bool,
    details: Option<&'a WifiConnectionDetail>,
    proxy_mode: Option<HttpProxyState>,
) -> RootWifiReadout<'a> {
    let link = visible_link(link, unsettled);
    let active = link == Wifi::Connected;
    let ssid = active.then_some(observed_ssid).flatten();
    // A scoped receipt must still identify an actual interface. This is not
    // a new probe; reject a malformed/empty receipt rather than fabricating
    // a route for the active health label.
    let details = if active { details.filter(|data|super::is_valid_net_device(&data.device)) } else { None };
    let dns = details.into_iter().flat_map(|data| &data.dns)
        .filter_map(|value| {
            let text = known(value)?;
            // Admit only DNS literals the actual scoped Details painter
            // can display before applying the bounded list. In particular
            // a prefix of rejected IPv6 entries must not starve the tail.
            match text.parse::<IpAddr>().ok()? {
                IpAddr::V4(ip) if !ip.is_unspecified() => Some(text),
                IpAddr::V6(ip) if super::ipv6_scope_rank(ip).is_some() => Some(text),
                _ => None,
            }
        }).take(8).collect();
    RootWifiReadout {
        link,
        ssid,
        ipv4: details.and_then(|data| ipv4(&data.ip4_address, true)),
        gateway: details.and_then(|data| ipv4(&data.gateway, false)),
        dns,
        no_dns_reported: details.is_some_and(|raw| raw.dns_report_complete && raw.dns.is_empty()),
        ipv6: None,
        gateway6: None,
        device: details.map(|data| data.device.as_str()),
        reachability: WifiReachability::Unknown,
        proxy_mode: proxy_mode.map(|mode| if active&&details.is_some() { mode } else { HttpProxyState::Unknown }),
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

    #[test]
    fn w52_wifi_link_detail_station_parses_only_independent_phy_directions() {
        let header = "Station 02:12:34:56:78:9A (on wlan1)\n";
        let tx = "\ttx bitrate:\t866.7 MBit/s VHT-MCS 9\n";
        let rx = "\trx bitrate:\t100.125 MBit/s 40MHz\n";
        let pair = format!("{header}\ttx bytes:\t999999\n\tsignal:\t-43 dBm\n{tx}{rx}");
        let read = |raw: &str| parse_station_rates(raw, "wlan1", "02:12:34:56:78:9a");
        assert_eq!(read(&pair), Some(WifiLinkRates { tx_kbps: Some(866_700), rx_kbps: Some(100_125) }));
        assert_eq!(read(&format!("{header}{tx}{tx}{rx}")),
            Some(WifiLinkRates { tx_kbps: None, rx_kbps: Some(100_125) }));
        assert_eq!(read(&format!("{header}{tx}\trx bitrate:\tNaN MBit/s\n")),
            Some(WifiLinkRates { tx_kbps: Some(866_700), rx_kbps: None }));
        for invalid in [
            pair.replace("wlan1", "wlan2"),
            pair.replace("02:12:34:56:78:9A", "02:12:34:56:78:9b"),
            format!("{pair}{header}{rx}"),
            format!("{header}\tlink ID: 1\n\t{tx}"),
            format!("{header}\trx bytes:\t900\n\ttx bitrate:\t0 MBit/s\n"),
            format!("{header}\ttx bitrate:\t1 GBit/s\n"),
            format!("{header}\trx bitrate:\t1e2 MBit/s\n"),
        ] {
            assert_eq!(read(&invalid), None, "{invalid}");
        }
        for invalid in ["00:00:00:00:00:00","ff:ff:ff:ff:ff:ff","01:12:34:56:78:9a","02:12:34:56:78:gg"] {
            assert!(station_peer(invalid).is_none());
        }
    }

    #[test]
    fn m52f_same_device_same_broadcast_new_peer_does_not_borrow_retired_station() {
        use super::super::{WifiBroadcast, WifiIpv6Readback, WifiRouteWitness};
        use std::time::{Duration, Instant};
        let device = "wlan-fixture";
        let ssid = "\u{6d4b}\u{8bd5}\u{65e0}\u{7ebf}\u{7f51}\u{7edc}\u{540c}\u{540d}A";
        let peer_a = "02:01:02:03:04:05";
        let peer_b = "02:01:02:03:04:06";
        let dump_a = format!("Station {peer_a} (on {device})\n\ttx bitrate:\t866.7 MBit/s\n");
        let dump_b = format!("Station {peer_b} (on {device})\n\trx bitrate:\t120.5 MBit/s\n");
        let mut first_witness = WifiRouteWitness {
            ap: Some("/synthetic/ap/1".into()), ip4: Some("/synthetic/ip4/1".into()),
            ip6: Some("/synthetic/ip6/1".into()), default4: true, default6: true,
            connectivity: [Some(4), Some(4)],
        };
        let mut new_witness = first_witness.clone();
        new_witness.ap = Some("/synthetic/ap/2".into());
        assert!(!first_witness.same_routes(&new_witness), "same device/name is not AP identity");
        assert_eq!(parse_station_rates(&dump_a, device, peer_b), None,
            "late station receipt from the previous BSSID on the same device");
        assert_eq!(parse_station_rates(&format!("{dump_a}{dump_b}"), device, peer_b), None);
        let next_rates = parse_station_rates(&dump_b, device, peer_b).unwrap();
        assert_eq!(next_rates, WifiLinkRates { tx_kbps: None, rx_kbps: Some(120_500) });
        let first = ScopedWifiReadback {
            network: WifiNetworkDetails {
                detail: WifiConnectionDetail { device: device.into(), ssid: "old profile".into(),
                    ip4_address: "192.0.2.10/24".into(), gateway: "192.0.2.1".into(),
                    dns: vec!["192.0.2.53".into()],
                    directional_link_rates: parse_station_rates(&dump_a, device, peer_a),
                    ..Default::default() },
                proxy: HttpProxyState::Automatic,
            },
            ap: Some(WifiBroadcast { ssid: ssid.into(), signal: Some(93) }),
            ipv6: WifiIpv6Readback::default(), link_rate_kbps: None, reachability: WifiReachability::Full,
        };
        let mut next = first.clone();
        next.network.detail.ssid = "new profile".into();
        next.network.detail.ip4_address.clear();
        next.network.detail.gateway.clear();
        next.network.detail.dns = vec!["fe80::53".into(),"2001:db8:abcd:ffff:eeee:dddd:cccc:53".into()];
        next.network.detail.directional_link_rates = Some(next_rates);
        next.network.proxy = HttpProxyState::NotConfigured;
        next.ipv6 = WifiIpv6Readback {address:Some(("2001:db8:abcd:ffff:eeee:dddd:cccc:10".parse().unwrap(),64)),
            gateway:Some("fe80::2".parse().unwrap())};
        next.ap.as_mut().unwrap().signal=Some(17);
        let opened=Instant::now();
        let old=(first,opened);
        let fresh=(next,opened+Duration::from_millis(1));
        let (prior,group)=project_bound(Wifi::Connected,false,Some(&old.0));
        assert_eq!(group.unwrap().ap.as_ref().unwrap().signal,Some(93));
        assert!(prior.detail_value().contains("192.0.2.53"));
        for (link,busy,receipt) in [(Wifi::Connected,false,ScopedWifiReadback::for_visit(Some(&old),opened)),
            (Wifi::Connected,true,Some(&old.0)),(Wifi::Disconnected,false,Some(&old.0))] {
            let (hidden,group)=project_bound(link,busy,receipt);
            assert!(group.is_none());
            assert_eq!((hidden.ssid,hidden.ipv4,hidden.gateway,hidden.gateway6.as_deref()),(None,None,None,None));
            assert!(hidden.dns.is_empty());
            assert_eq!(hidden.reachability,WifiReachability::Unknown);
        }
        let (mut current,group)=project_bound(Wifi::Connected,false,
            ScopedWifiReadback::for_visit(Some(&fresh),opened));
        current.settle_default_interfaces([(Some("eth-fixture"),false),(Some(device),false)]);
        let group=group.unwrap();
        assert_eq!(current.ssid,Some(ssid));
        assert_eq!(group.ap.as_ref().unwrap().signal,Some(17));
        assert_eq!(group.network.detail.directional_link_rates,Some(next_rates));
        assert_eq!(current.scoped_wifi_proxy_mode(),HttpProxyState::NotConfigured);
        assert_eq!(current.gateway6.as_deref(),Some("fe80::2%wlan-fixture"));
        assert!(current.detail_value().contains("fe80::53%wlan-fixture"));
        assert!(!current.detail_value().contains("192.0.2."));
        first_witness.ap = new_witness.ap.clone();
        assert!(first_witness.same_routes(&new_witness));
    }

    #[test]
    fn proxy_summary_only_sees_the_scheme_and_reconnect_retires_old_routes() {
        let proxy = configured_proxy(|k| (k == "ALL_PROXY").then(|| "socks5h://demo:fixture@example.invalid/secret".to_owned()));
        assert_eq!(proxy, Some(ProxyKind::Socks));
        let readout = project(Wifi::Connected, Some("old"), true, None, None);
        assert_eq!(readout.link, Wifi::Unknown);
        let text = append_proxy_hint(readout.detail_value(), proxy);
        assert!(text.contains("SOCKS"));
        for hidden in ["old", "demo", "fixture", "example.invalid", "secret"] { assert!(!text.contains(hidden)); }
        assert!(configured_proxy(|_| None).is_none());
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
    fn w51_broadcast_identity_preserves_exact_spaces_and_rejects_bad_receipt(){
        let detail=worker();
        let current=association(7);
        let named="  Example WiFi  ";
        let shown=project(Wifi::Connected,Some(named),false,Some(current),Some(CachedRoutes{
            association:Some(current),detail:&detail,
        }));
        assert_eq!(shown.ssid,Some(named));
        assert!(shown.detail_value().starts_with(&format!("{named} · ")));
        let zero=association(0);
        let retired=project(Wifi::Connected,Some(named),false,Some(zero),Some(CachedRoutes{
            association:Some(zero),detail:&detail,
        }));
        assert_eq!(retired.ipv4,None);
        assert!(retired.dns.is_empty());
        for bad in ["   ","--","123456789012345678901234567890123","bad\nname"]{
            assert_eq!(project(Wifi::Connected,Some(bad),false,None,None).ssid,None);
        }
        let malformed=WifiNetworkDetails{detail:WifiConnectionDetail{device:String::new(),..detail},proxy:HttpProxyState::Automatic};
        let invalid=project_scoped(Wifi::Connected,Some(named),false,Some(&malformed));
        assert_eq!((invalid.ssid,invalid.ipv4,invalid.gateway),(None,None,None));
        assert_eq!(invalid.proxy_mode,Some(HttpProxyState::Unknown));
        assert!(invalid.dns.is_empty());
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

    #[test]
    fn w38_unsettled_projection_does_not_publish_previous_disconnection_or_route() {
        let receipt = WifiNetworkDetails {
            detail: worker(),
            proxy: HttpProxyState::Automatic,
        };
        for link in [Wifi::Connected, Wifi::Disconnected, Wifi::Unavailable] {
            let projection = project_scoped(link, Some("Old broadcast"), true, Some(&receipt));
            let expected = if link == Wifi::Unavailable { link } else { Wifi::Unknown };
            assert_eq!(projection.link, expected);
            assert_eq!((projection.ssid, projection.ipv4, projection.gateway), (None, None, None));
            assert!(projection.dns.is_empty());
            assert_eq!(projection.proxy_mode, Some(HttpProxyState::Unknown));
        }
        let projection = project_scoped(Wifi::Disconnected, None, false, Some(&receipt));
        assert_eq!(projection.link, Wifi::Disconnected);
        assert!(projection.dns.is_empty());
    }

    #[test]
    fn w52_wifi_projection_retires_old_connecting_without_claiming_disconnection() {
        let receipt = WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::Automatic };
        for (link, unsettled, expected) in [
            (Wifi::Connecting, false, Wifi::Connecting),
            (Wifi::Connecting, true, Wifi::Unknown),
            (Wifi::Unknown, true, Wifi::Unknown),
            (Wifi::Unavailable, true, Wifi::Unavailable),
            (Wifi::Blocked, true, Wifi::Blocked),
        ] {
            let shown = project_scoped(link, Some("Off-scope broadcast"), unsettled, Some(&receipt));
            assert_eq!(shown.link, expected);
            assert_eq!((shown.ssid, shown.ipv4, shown.gateway), (None, None, None));
            assert!(shown.dns.is_empty());
            assert_eq!(shown.proxy_mode, Some(HttpProxyState::Unknown));
        }
    }

    #[test]
    fn w52_published_wifi_badge_respects_radio_evidence_and_withdrawal() {
        assert_eq!(published_link(Wifi::Connected, false, false), Wifi::Connected);
        assert_eq!(published_link(Wifi::Connecting, false, false), Wifi::Connecting);
        assert_eq!(published_link(Wifi::Connecting, false, true), Wifi::Unknown);
        assert_eq!(published_link(Wifi::Blocked, false, true), Wifi::Blocked);
        assert_eq!(published_link(Wifi::Unavailable, false, true), Wifi::Unavailable);
        for prior in [Wifi::Connected, Wifi::Connecting, Wifi::Blocked, Wifi::Unavailable] {
            assert_eq!(published_link(prior, true, false), Wifi::Unknown);
        }
    }

    #[test]
    fn w40_scoped_ipv6_resolver_remains_available_without_claiming_a_telemetry_ssid() {
        let detail = parse_nmcli_device_detail(concat!(
            "GENERAL.DEVICE:wlan-test\nGENERAL.TYPE:wifi\nGENERAL.STATE:100\n",
            "GENERAL.CONNECTION:Profile alias\nIP6.DNS[1]:2001\\:db8\\:\\:53\n",
        )).unwrap();
        let receipt = WifiNetworkDetails { detail, proxy: HttpProxyState::Unknown };
        for label in ["Previous hotspot", "Same broadcast name"] {
            let readout = project_scoped(Wifi::Connected, Some(label), false, Some(&receipt));
            assert_eq!(readout.ssid, None);
            assert_eq!((readout.ipv4, readout.gateway), (None, None));
            assert_eq!(readout.dns, ["2001:db8::53"]);
            let text = readout.detail_value();
            assert!(text.contains("2001:db8::53"));
            assert!(!text.contains(label) && !text.contains("Profile alias"));
        }
    }

    #[test]
    fn w52_m24r_scoped_dns_valid_tail_survives_rejected_prefix_without_cross_link() {
        let mut group=ScopedWifiReadback {
            network:WifiNetworkDetails {detail:worker(),proxy:HttpProxyState::Unknown},
            ap:None,ipv6:super::super::WifiIpv6Readback::default(),
            link_rate_kbps:None,reachability:WifiReachability::Unknown,
        };
        let invalid=["::1","ff02::1","::ffff:192.0.2.99","::","::1","ff05::53","invalid","fe80::53%foreign"];
        group.network.detail.dns=invalid.into_iter().map(str::to_owned)
            .chain(["2001:db8::53".into(),"fe80::53".into(),"127.0.0.53".into()]).collect();
        let (shown,admitted)=project_bound(Wifi::Connected,false,Some(&group));
        assert!(admitted.is_some());
        assert_eq!(shown.dns,vec!["2001:db8::53","fe80::53","127.0.0.53"]);
        assert!(shown.detail_value().contains("2001:db8::53, fe80::53%wlan-test, 127.0.0.53"));
        for (link,blocked) in [(Wifi::Connected,true),(Wifi::Disconnected,false)] {
            let (shown,admitted)=project_bound(link,blocked,Some(&group));
            assert!(admitted.is_none() && shown.dns.is_empty());
            assert!(!shown.detail_value().contains("2001:db8::53"));
        }
    }

    #[test]
    fn w52_bound_network_group_never_keeps_an_invalid_interface_scope() {
        let mut group = ScopedWifiReadback {
            network: WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::Unknown },
            ap: Some(super::super::WifiBroadcast { ssid: "Synthetic AP".into(), signal: Some(50) }),
            ipv6: super::super::WifiIpv6Readback {
                address: Some(("2001:db8::17".parse().unwrap(), 64)),
                gateway: Some("fe80::1".parse().unwrap()),
            },
            link_rate_kbps: Some(1000), reachability: WifiReachability::Full,
        };
        assert!(project_bound(Wifi::Connected, false, Some(&group)).1.is_some());
        group.network.detail.device = "other%fixture".into();
        let (shown, admitted) = project_bound(Wifi::Connected, false, Some(&group));
        assert!(admitted.is_none());
        assert_eq!((shown.ssid, shown.ipv4, shown.gateway), (None, None, None));
        assert!(shown.dns.is_empty());
        assert_eq!(shown.reachability, WifiReachability::Unknown);
    }

    #[test]
    fn w52_bound_wifi_readout_distinguishes_link_local_internet_and_recovery() {
        let mut group = ScopedWifiReadback {
            network: WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::Unknown },
            ap: None, ipv6: super::super::WifiIpv6Readback::default(),
            link_rate_kbps: None, reachability: WifiReachability::Full,
        };
        for invalid in ["", "0.0.0.0/24", "127.0.0.1/8", "224.0.0.1/24", "192.0.2.255/24"] {
            group.network.detail.ip4_address = invalid.into();
            let (shown, admitted) = project_bound(Wifi::Connected, false, Some(&group));
            assert!(admitted.is_some());
            assert_eq!(shown.link, Wifi::Connected);
            assert_eq!(shown.ipv4, None);
            assert_eq!(shown.reachability, WifiReachability::Unknown);
        }
        group.reachability = WifiReachability::NoInternet;
        assert_eq!(project_bound(Wifi::Connected, false, Some(&group)).0.reachability,
            WifiReachability::NoInternet);
        group.network.detail.ip4_address = "169.254.10.2/16".into();
        group.reachability = WifiReachability::Limited;
        assert_eq!(project_bound(Wifi::Connected, false, Some(&group)).0.reachability, WifiReachability::Limited);
        group.reachability = WifiReachability::Full;
        assert_eq!(project_bound(Wifi::Connected, false, Some(&group)).0.reachability, WifiReachability::Unknown);
        group.network.detail.ip4_address.clear();
        group.ipv6.address = Some(("2001:db8::17".parse().unwrap(), 64));
        assert_eq!(project_bound(Wifi::Connected, false, Some(&group)).0.reachability, WifiReachability::Full);
        let (busy, admitted) = project_bound(Wifi::Connected, true, Some(&group));
        assert!(admitted.is_none());
        assert_eq!((busy.link, busy.reachability, busy.ipv4), (Wifi::Unknown, WifiReachability::Unknown, None));
        group.ipv6.address = None;
        group.network.detail.ip4_address = "192.0.2.10/24".into();
        let (recovered, admitted) = project_bound(Wifi::Connected, false, Some(&group));
        assert!(admitted.is_some());
        assert_eq!((recovered.link,recovered.reachability,recovered.ipv4),
            (Wifi::Connected, WifiReachability::Full, Some("192.0.2.10/24")));
    }

    #[test]
    fn w52_root_dualstack_independent_default_conflict_never_relabels_wifi_or_dns() {
        let mut sample = ScopedWifiReadback {
            network: WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::NotConfigured },
            ap: Some(super::super::WifiBroadcast { ssid: "Synthetic dualstack".into(), signal: Some(74) }),
            ipv6: super::super::WifiIpv6Readback {
                address: Some(("2001:db8::17".parse().unwrap(),64)),
                gateway: Some("fe80::1".parse().unwrap()),
            },
            link_rate_kbps: None,
            reachability: WifiReachability::Limited,
        };
        sample.network.detail.dns = vec!["192.0.2.53".into(), "2001:db8::53".into()];
        let (mut split, admitted) = project_bound(Wifi::Connected, false, Some(&sample));
        assert!(admitted.is_some());
        split.settle_default_interfaces([(Some("vpn-fixture"), false), (Some("wlan-test"), false)]);
        assert_eq!(split.gateway,None);
        assert_eq!(split.gateway6.as_deref(),Some("fe80::1%wlan-test"));
        assert_eq!(split.ipv4,Some("192.0.2.10/24"));
        assert_eq!(split.ipv6.as_deref(),Some("2001:db8::17/64"));
        assert_eq!(split.dns,["192.0.2.53","2001:db8::53"]);
        assert_eq!(split.ssid,Some("Synthetic dualstack"));
        assert_eq!(split.reachability,WifiReachability::Limited);
        let (mut changed, _) = project_bound(Wifi::Connected, false, Some(&sample));
        changed.settle_default_interfaces([(Some("wlan-test"), false), (Some("eth-fixture"), false)]);
        assert_eq!(changed.gateway,Some("192.0.2.1"));
        assert_eq!(changed.gateway6,None);
        let (mut unproved, _) = project_bound(Wifi::Connected, false, Some(&sample));
        unproved.settle_default_interfaces([(None, false), (Some("invalid%fixture"), false)]);
        assert_eq!(unproved.gateway,Some("192.0.2.1"));
        assert_eq!(unproved.gateway6.as_deref(),Some("fe80::1%wlan-test"));
        let (mut retired, _) = project_bound(Wifi::Connected, true, Some(&sample));
        retired.settle_default_interfaces([(Some("wlan-test"), false), (Some("wlan-test"), false)]);
        assert!(retired.gateway.is_none() && retired.gateway6.is_none() && retired.dns.is_empty());
        assert_eq!(retired.reachability,WifiReachability::Unknown);
    }

    #[test]
    fn w53_root_verified_absent_gateway_retires_only_the_observed_family() {
        let mut sample = ScopedWifiReadback {
            network: WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::NotConfigured },
            ap: Some(super::super::WifiBroadcast { ssid: "Synthetic dualstack".into(), signal: Some(74) }),
            ipv6: super::super::WifiIpv6Readback {
                address: Some(("2001:db8::17".parse().unwrap(), 64)),
                gateway: Some("fe80::1".parse().unwrap()),
            },
            link_rate_kbps: None, reachability: WifiReachability::Limited,
        };
        sample.network.detail.dns = vec!["192.0.2.53".into(), "2001:db8::53".into()];
        for (defaults, expected4, expected6) in [
            ([(Some("eth-fixture"), false), (None, false)], None, Some("fe80::1%wlan-test")),
            ([(None, true), (None, false)], None, Some("fe80::1%wlan-test")),
            ([(None, false), (None, true)], Some("192.0.2.1"), None),
            ([(None, true), (None, true)], None, None),
            ([(None, false), (None, false)], Some("192.0.2.1"), Some("fe80::1%wlan-test")),
            ([(Some("wlan-test"), false), (Some("wlan-test"), false)], Some("192.0.2.1"), Some("fe80::1%wlan-test")),
        ] {
            let (mut root, receipt) = project_bound(Wifi::Connected, false, Some(&sample));
            assert!(receipt.is_some());
            root.settle_default_interfaces(defaults);
            assert_eq!(root.gateway, expected4);
            assert_eq!(root.gateway6.as_deref(), expected6);
            assert_eq!(root.ipv4, Some("192.0.2.10/24"));
            assert_eq!(root.ipv6.as_deref(), Some("2001:db8::17/64"));
            assert_eq!(root.dns, ["192.0.2.53", "2001:db8::53"]);
            assert_eq!(root.ssid, Some("Synthetic dualstack"));
            assert_eq!(root.reachability, WifiReachability::Limited);
        }
    }

    #[test]
    fn m47f_same_ssid_reconnect_keeps_link_and_witnessed_internet_separate() {
        use super::super::{WifiBroadcast, WifiIpv6Readback, WifiRouteWitness};
        use std::time::{Duration, Instant};

        let opened = Instant::now();
        let old_sample = opened - Duration::from_millis(1);
        let new_sample = opened + Duration::from_millis(1);
        let ap = || Some(WifiBroadcast { ssid: "Same synthetic SSID".into(), signal: Some(72) });
        let a = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/10".into()),
            ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
            ip6: None,
            default4: true,
            default6: false,
            connectivity: [Some(4), None],
        };
        let mut b = WifiRouteWitness {
            ap: Some("/org/freedesktop/NetworkManager/AccessPoint/20".into()),
            ip4: None,
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()),
            default4: false,
            default6: false,
            connectivity: [None, Some(1)],
        };
        let mut a_group = a.finish(worker(), WifiIpv6Readback::default(), HttpProxyState::Automatic, ap());
        a_group.reachability = a.stable_reachability(&a, &a_group.network.detail, &a_group.ipv6);
        let a_receipt = Some((a_group, old_sample));
        let old = ScopedWifiReadback::for_visit(a_receipt.as_ref(), opened - Duration::from_millis(2));
        let (first, owner) = project_bound(Wifi::Connected, false, old);
        assert_eq!(owner.unwrap().network.detail.device, "wlan-test");
        assert_eq!((first.link, first.reachability, first.gateway),
            (Wifi::Connected, WifiReachability::Full, Some("192.0.2.1")));

        // Retries cannot promote a delayed old sample into the new visit,
        // and an otherwise admissible receipt cannot bypass in-flight/cancel.
        assert!(ScopedWifiReadback::for_visit(a_receipt.as_ref(), opened).is_none());
        for (link, busy, receipt) in [
            (Wifi::Connected, false, ScopedWifiReadback::for_visit(a_receipt.as_ref(), opened)),
            (Wifi::Connecting, true, old),
            (Wifi::Disconnected, false, old),
        ] {
            let (mut hidden, owner) = project_bound(link, busy, receipt);
            hidden.settle_default_interfaces([(Some("wlan-test"), false), (None, true)]);
            assert!(owner.is_none());
            assert_eq!(hidden.reachability, WifiReachability::Unknown);
            assert!(hidden.dns.is_empty());
            assert!(!hidden.detail_value().contains("192.0.2."));
        }

        // The second adapter uses the same SSID and even the same profile label;
        // the closing AP/config objects, not the label, admit this new receipt.
        let mut detail = worker();
        detail.device = "wlan-next".into();
        detail.dns = vec!["fe80::53".into()];
        let v6 = WifiIpv6Readback {
            address: Some(("2001:db8::20".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        let group = |witness: &WifiRouteWitness| {
            let mut next = witness.finish(detail.clone(), v6.clone(), HttpProxyState::NotConfigured, ap());
            next.reachability = witness.stable_reachability(witness, &next.network.detail, &next.ipv6);
            next
        };
        let b_receipt = Some((group(&b), new_sample));
        let current = ScopedWifiReadback::for_visit(b_receipt.as_ref(), opened);
        let (mut local, owner) = project_bound(Wifi::Connected, false, current);
        local.settle_default_interfaces([(None, true), (None, true)]);
        assert_eq!(owner.unwrap().network.detail.device, "wlan-next");
        assert!(!a.same_routes(&b));
        assert_eq!((local.link, local.reachability, local.ssid),
            (Wifi::Connected, WifiReachability::NoInternet, Some("Same synthetic SSID")));
        assert_eq!((local.ipv4, local.gateway, local.gateway6.as_deref()), (None, None, None));
        assert!(local.detail_value().contains("fe80::53%wlan-next"));

        b.default6 = true;
        let unverified = group(&b);
        assert_eq!(project_bound(Wifi::Connected, false, Some(&unverified)).0.reachability,
            WifiReachability::NoInternet); // an attributable IPv6 default is not Internet proof
        b.connectivity[1] = Some(4);
        let recovered = group(&b);
        let (mut online, owner) = project_bound(Wifi::Connected, false, Some(&recovered));
        online.settle_default_interfaces([(Some("eth-fixture"), false), (Some("wlan-next"), false)]);
        assert!(owner.is_some());
        assert_eq!((online.link, online.reachability, online.gateway6.as_deref()),
            (Wifi::Connected, WifiReachability::Full, Some("fe80::1%wlan-next")));
        assert!(online.detail_value().contains("2001:db8::20/64"));
        assert!(!online.detail_value().contains("192.0.2."));

        let (mut switched, _) = project_bound(Wifi::Connected, false, Some(&recovered));
        switched.settle_default_interfaces([(Some("eth-fixture"), false), (Some("vpn-fixture"), false)]);
        assert_eq!((switched.link, switched.reachability, switched.gateway6.as_deref()),
            (Wifi::Connected, WifiReachability::Full, None));
        assert!(switched.detail_value().contains("fe80::53%wlan-next"));
    }

    #[test]
    fn w52_roam_root_shows_only_current_dual_stack_and_portal_evidence() {
        // Two distinct complete readbacks can share a broadcast SSID. An
        // absent/retired group never inherits the previous group's fields.
        let mut group = ScopedWifiReadback {
            network: WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::NotConfigured },
            ap: Some(super::super::WifiBroadcast { ssid: "Same synthetic SSID".into(), signal: Some(65) }),
            ipv6: super::super::WifiIpv6Readback::default(),
            link_rate_kbps: None,
            reachability: WifiReachability::Full,
        };
        let (first, admitted) = project_bound(Wifi::Connected, false, Some(&group));
        assert!(admitted.is_some());
        assert!(first.detail_value().contains("192.0.2.10/24"));
        assert_eq!(first.reachability, WifiReachability::Full);
        for (link, pending, receipt) in [
            (Wifi::Connected, false, None),
            (Wifi::Connected, true, Some(&group)),
            (Wifi::Disconnected, false, Some(&group)),
        ] {
            let (retired, admitted) = project_bound(link, pending, receipt);
            assert!(admitted.is_none());
            assert_eq!(retired.reachability, WifiReachability::Unknown);
            assert!(!retired.detail_value().contains("192.0.2.10"));
            assert!(!retired.detail_value().contains("Same synthetic SSID"));
        }
        group.network.detail.ip4_address.clear();
        group.network.detail.gateway.clear();
        group.network.detail.dns = vec!["fe80::53".into(), "2001:db8::53".into()];
        group.ipv6.address = Some(("2001:db8::17".parse().unwrap(), 64));
        group.ipv6.gateway = Some("fe80::1".parse().unwrap());
        for reachability in [WifiReachability::Full, WifiReachability::Portal,
            WifiReachability::Limited, WifiReachability::NoInternet] {
            group.reachability = reachability;
            let (shown, admitted) = project_bound(Wifi::Connected, false, Some(&group));
            assert!(admitted.is_some());
            assert_eq!(shown.ssid, Some("Same synthetic SSID"));
            assert_eq!(shown.ipv4, None);
            assert_eq!(shown.reachability, reachability);
            let detail = shown.detail_value();
            assert!(detail.contains("IPv6 2001:db8::17/64"));
            assert!(detail.contains("IPv6 GW fe80::1%wlan-test"));
            assert!(detail.contains("fe80::53%wlan-test, 2001:db8::53"));
            assert!(!detail.contains("192.0.2."));
        }
        group.ipv6.address = Some(("::1".parse().unwrap(), 64));
        group.ipv6.gateway = None;
        group.reachability = WifiReachability::Full;
        let (shown, _) = project_bound(Wifi::Connected, false, Some(&group));
        assert_eq!(shown.reachability, WifiReachability::Unknown);
        assert!(!shown.detail_value().contains("IPv6 ::1"));
        group.network.detail.device = "invalid%fixture".into();
        let (shown, admitted) = project_bound(Wifi::Connected, false, Some(&group));
        assert!(admitted.is_none());
        assert!(!shown.detail_value().contains("wlan-test"));
        assert_eq!(shown.reachability, WifiReachability::Unknown);
    }

    #[test]
    fn w11_network_scoped_projection_drops_busy_route_and_proxy() {
        let proven = WifiNetworkDetails { detail: worker(), proxy: HttpProxyState::Automatic };
        let readout = project_scoped(Wifi::Connected, Some("Broadcast"), false, Some(&proven));
        assert_eq!(readout.ipv4, Some("192.0.2.10/24"));
        assert_eq!(readout.ssid, None);
        assert_eq!(readout.proxy_mode, Some(HttpProxyState::Automatic));
        assert!(!readout.detail_value().contains("Meeting Room Profile"));
        for (link, busy) in [(Wifi::Connected, true), (Wifi::Disconnected, false)] {
            let retired = project_scoped(link, Some("Broadcast"), busy, Some(&proven));
            assert_eq!((retired.ssid, retired.ipv4, retired.gateway), (None, None, None));
            assert!(retired.dns.is_empty());
            assert_eq!(retired.detail_value(), i18n::t!("Unknown"));
        }
        let missing = project_scoped(Wifi::Connected, Some("Broadcast"), false, None);
        assert_eq!(missing.ssid, Some("Broadcast"));
        assert_eq!(missing.proxy_mode, Some(HttpProxyState::Unknown));
        assert_eq!(missing.ipv4, None);
    }

    #[test]
    fn m53l_roam_portal_retires_whole_receipt_across_wired_gap_and_dualstack_return() {
        use super::super::{WifiBroadcast, WifiIpv6Readback, WifiRouteWitness};
        use std::time::{Duration, Instant};

        let on = Instant::now();
        let reopened = on + Duration::from_millis(10);
        let ssid = || Some(WifiBroadcast { ssid: "Same synthetic SSID".into(), signal: Some(71) });
        let old = WifiRouteWitness {
            ap: Some("/synthetic/ap/1".into()), ip4: Some("/synthetic/ip4/1".into()),
            ip6: Some("/synthetic/ip6/1".into()), default4: true, default6: true,
            connectivity: [Some(2), Some(2)],
        };
        let mut next = WifiRouteWitness {
            ap: Some("/synthetic/ap/2".into()), ip4: None,
            ip6: None, default4: false, default6: false, connectivity: [None, None],
        };
        let prior_ip6 = WifiIpv6Readback {
            address: Some(("2001:db8:1::10".parse().unwrap(), 64)),
            gateway: Some("fe80::11".parse().unwrap()),
        };
        let mut prior_detail = worker();
        prior_detail.dns = vec!["192.0.2.53".into(), "fe80::51".into()];
        let mut prior = old.finish(prior_detail, prior_ip6, HttpProxyState::Automatic, ssid());
        prior.reachability = old.stable_reachability(&old, &prior.network.detail, &prior.ipv6);
        let prior = (prior, on);
        let mut first = project_bound(Wifi::Connected, false, Some(&prior.0)).0;
        first.settle_default_interfaces([(Some("wlan-test"), false); 2]);
        assert_eq!(first.reachability, WifiReachability::Portal);
        assert_eq!(wifi_reachability_label(first.reachability), i18n::t!("Captive portal"));
        assert_eq!(first.scoped_wifi_proxy_mode(), HttpProxyState::Automatic);
        assert!(first.detail_value().contains("2001:db8:1::10/64"));
        assert!(first.detail_value().contains("fe80::11%wlan-test"));
        assert!(first.detail_value().contains("fe80::51%wlan-test"));

        // A default switch alone does not disconnect an associated Wi-Fi.
        // Its separate local details remain honest, its old default gateways do not.
        let mut nondefault = project_bound(Wifi::Connected, false, Some(&prior.0)).0;
        nondefault.settle_default_interfaces([(Some("eth-fixture"), false), (Some("vpn-fixture"), false)]);
        assert_eq!((nondefault.gateway, nondefault.gateway6.as_deref()), (None, None));
        assert_eq!(nondefault.reachability, WifiReachability::Portal);
        assert_eq!(nondefault.scoped_wifi_proxy_mode(), HttpProxyState::Automatic);

        // A same-device, same-SSID reconnect gets a new visit and new AP/config.
        // A receipt started before or exactly at the floor is never current.
        assert!(!old.same_routes(&next));
        let at_floor = (prior.0.clone(), reopened);
        for (link, pending, receipt) in [
            (Wifi::Disconnected, false, Some(&prior.0)),
            (Wifi::Connected, true, Some(&prior.0)),
            (Wifi::Connected, false, ScopedWifiReadback::for_visit(Some(&prior), reopened)),
            (Wifi::Connected, false, ScopedWifiReadback::for_visit(Some(&at_floor), reopened)),
        ] {
            let (mut row, admitted) = project_bound(link, pending, receipt);
            row.settle_default_interfaces([(Some("eth-fixture"), false), (None, true)]);
            assert!(admitted.is_none());
            assert_eq!((row.ssid, row.ipv4, row.ipv6.as_deref(), row.gateway, row.gateway6.as_deref()),
                (None, None, None, None, None));
            assert_eq!(row.reachability, WifiReachability::Unknown);
            assert_eq!(row.scoped_wifi_proxy_mode(), HttpProxyState::Unknown);
            assert!(row.dns.is_empty());
            for stale in ["192.0.2.", "2001:db8:1::", "fe80::51", "fe80::11", "Same synthetic SSID"] {
                assert!(!row.detail_value().contains(stale), "{stale}");
            }
        }

        // A new group may prove the AP before either lease is ready.
        // Real producer finish must strip stale family payload, while retaining
        // the verified new SSID. Missing resolver evidence is Unknown, not empty.
        let mut premature = next.finish(prior.0.network.detail.clone(), prior.0.ipv6.clone(),
            HttpProxyState::Unknown, ssid());
        premature.reachability = next.stable_reachability(&next, &premature.network.detail, &premature.ipv6);
        let (mut local, admitted) = project_bound(Wifi::Connected, false, Some(&premature));
        local.settle_default_interfaces([(None, true); 2]);
        assert!(admitted.is_some());
        assert_eq!(local.ssid, Some("Same synthetic SSID"));
        assert_eq!((local.ipv4, local.ipv6.as_deref(), local.gateway, local.gateway6.as_deref()),
            (None, None, None, None));
        assert!(local.dns.is_empty() && !local.no_dns_reported);
        assert_eq!(local.reachability, WifiReachability::Unknown);
        assert_eq!(local.scoped_wifi_proxy_mode(), HttpProxyState::Unknown);
        assert!(!local.detail_value().contains("2001:db8:1::"));

        next.ip4 = Some("/synthetic/ip4/2".into());
        next.ip6 = Some("/synthetic/ip6/2".into());
        next.default4 = true;
        next.default6 = true;
        next.connectivity = [Some(4), Some(4)];
        let mut fresh_detail = worker();
        fresh_detail.ip4_address = "198.51.100.20/24".into();
        fresh_detail.gateway = "198.51.100.1".into();
        fresh_detail.dns = vec!["198.51.100.53".into(), "fe80::52".into()];
        let mut fresh = next.finish(fresh_detail, WifiIpv6Readback {
            address: Some(("2001:db8:2::20".parse().unwrap(), 64)),
            gateway: Some("fe80::22".parse().unwrap()),
        }, HttpProxyState::NotConfigured, ssid());
        fresh.reachability = next.stable_reachability(&next, &fresh.network.detail, &fresh.ipv6);
        let fresh = (fresh, reopened + Duration::from_millis(1));
        let current = ScopedWifiReadback::for_visit(Some(&fresh), reopened);
        for (defaults, v4, v6) in [
            ([(Some("eth-fixture"), false), (None, true)], None, None),
            ([(None, true), (Some("wlan-test"), false)], None, Some("fe80::22%wlan-test")),
            ([(Some("wlan-test"), false), (Some("wlan-test"), false)], Some("198.51.100.1"), Some("fe80::22%wlan-test")),
        ] {
            let (mut shown, admitted) = project_bound(Wifi::Connected, false, current);
            shown.settle_default_interfaces(defaults);
            assert!(admitted.is_some());
            assert_eq!((shown.gateway, shown.gateway6.as_deref()), (v4, v6));
            assert_eq!(shown.ssid, Some("Same synthetic SSID"));
            assert_eq!(shown.reachability, WifiReachability::Full);
            assert_eq!(shown.scoped_wifi_proxy_mode(), HttpProxyState::NotConfigured);
            assert_eq!(shown.ipv4, Some("198.51.100.20/24"));
            assert_eq!(shown.ipv6.as_deref(), Some("2001:db8:2::20/64"));
            assert_eq!(shown.dns, ["198.51.100.53", "fe80::52"]);
            let detail = shown.detail_value();
            assert!(detail.contains("fe80::52%wlan-test"));
            for stale in ["192.0.2.", "2001:db8:1::", "fe80::51", "fe80::11", "eth-fixture", "vpn-fixture"] {
                assert!(!detail.contains(stale), "{stale}");
            }
            assert_ne!(wifi_reachability_label(shown.reachability), i18n::t!("Captive portal"));
        }
    }

}
