//! Read-only Odin telemetry. No service, account or wireless profile identifiers.
use super::SystemStatus;
use super::super::perf_hud_layout::{
    ExternalInput, HudBatteryValues, HudSensorReadout, ODIN_HOST_TEMP_MAX_C, ODIN_HOST_TEMP_MIN_C, PackReadout,
    instant_supply_mw,
};
use i18n::t;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Read-only Armada charging/battery ETA helper binary on Odin 3.
pub(crate) const ARMADA_CHARGING_ETA_BIN: &str = "/usr/libexec/armada/armada-steam-charging-eta";
const CHARGING_ETA_CACHE_TTL: Duration = Duration::from_secs(15);
const CHARGING_ETA_TIMEOUT: Duration = Duration::from_millis(800);
const CHARGING_ETA_POLL_STEP: Duration = Duration::from_millis(25);
const CHARGING_ETA_MAX_BYTES: u64 = 512;
const CHARGING_ETA_MAX_SECS: u32 = 604_800; // 7 days upper bound
const CHARGING_ETA_MAX_MINS: u32 = CHARGING_ETA_MAX_SECS / 60;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Charge {
    #[default]
    Unknown,
    Charging,
    Full,
    Discharging,
    Stopped,
}

impl Charge {
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "full" => Self::Full,
            "discharging" => Self::Discharging,
            "not charging" | "stopped" => Self::Stopped,
            _ => Self::Unknown,
        }
    }
}

/// Battery fields come from the selected pack; input comes from an online supply. Absence
/// never changes the refresh policy or implies a healthy battery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Details {
    seconds: Option<u32>,
    tenths: Option<i16>,
    power_mw: Option<u32>,
    ac_input_mw: Option<u32>,
    // Some only for a complete, consistent /run/vpower reading.
    vpower_ac: Option<bool>,
    // Only the existing physical background battery worker supplies this
    // paired pinned readback, with its actual read-time wake generation.
    active_charge: Option<(u64, super::armada_power::ActiveChargeReadback)>,
    fault: bool,
    low: bool,
}

/// Parse instantaneous battery power draw in milliwatts, guarding against
/// Qualcomm `qcom-battmgr` unsigned 32-bit negative-rate wraparound values
/// (e.g. `4294967295` µW / `~4294 W` when full or transitioning) and other
/// driver sentinels.
fn parse_power_mw<'a>(get: &impl Fn(&str) -> Option<&'a str>) -> Option<u32> {
    // Status describes direction, not whether the instrument can be read.
    instant_supply_mw(get).and_then(watts_mw)
}

// Preserve a measured zero; do not turn a sentinel into a plausible boundary.
fn watts_mw(value: u32) -> Option<u32> {
    (value == 0 || (50..=250_000).contains(&value)).then_some(value)
}

impl Details {
    fn read<'a>(get: &impl Fn(&str) -> Option<&'a str>, charge: Charge, level: Option<u8>) -> Self {
        let fault = matches!(
            get("HEALTH").unwrap_or_default().to_ascii_lowercase().as_str(),
            "overheat"
                | "cold"
                | "dead"
                | "over voltage"
                | "over current"
                | "unspecified failure"
                | "watchdog timer expire"
                | "safety timer expire"
        );
        let low = level.is_none()
            && matches!(get("CAPACITY_LEVEL").unwrap_or_default().to_ascii_lowercase().as_str(), "low" | "critical");
        // Display bounds filter sentinels and unit mismatches. They are
        // neither thermal limits nor inputs to any power policy.
        let tenths = get("TEMP").and_then(|s| s.parse().ok()).filter(|v| (-600..=1500).contains(v));
        let power_mw = parse_power_mw(get);
        let keys = match charge {
            Charge::Charging => ["TIME_TO_FULL_AVG", "TIME_TO_FULL_NOW"],
            Charge::Discharging => ["TIME_TO_EMPTY_AVG", "TIME_TO_EMPTY_NOW"],
            _ => return Self { seconds: None, tenths, power_mw, fault, low, ..Self::default() },
        };
        let seconds = keys
            .into_iter()
            .find_map(|key| get(key)?.parse::<u32>().ok().filter(|&s| (1..=604800).contains(&s) && s != 65535));
        Self { seconds, tenths, power_mw, fault, low, ..Self::default() }
    }

    fn display_mw(self, charge: Charge) -> Option<u32> {
        if matches!(charge, Charge::Full | Charge::Stopped) && self.vpower_ac != Some(false)
            && self.power_mw.is_none_or(|mw| mw < 50) {
            self.ac_input_mw.and_then(watts_mw).or_else(|| self.power_mw.and_then(watts_mw))
        } else { self.power_mw.and_then(watts_mw) }
    }

    fn common(&mut self, other: Self) {
        if self.seconds != other.seconds {
            self.seconds = None;
        }
        if self.tenths != other.tenths {
            self.tenths = None;
        }
        if self.power_mw != other.power_mw {
            self.power_mw = None;
        }
        self.fault |= other.fault;
        self.low |= other.low;
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Battery {
    #[default]
    Unknown,
    Absent,
    Present {
        percent: Option<u8>,
        charge: Charge,
        details: Details,
    },
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wifi {
    #[default]
    Unknown,
    Connected,
    Disconnected,
    Connecting,
    /// Wi-Fi radio is confirmed off (radio readback, rfkill or airplane mode).
    Blocked,
    /// Wi-Fi adapter is absent or hardware-blocked.
    Unavailable,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct WifiDetails {
    /// Sanitized active SSID when connected and readable; spacing participates in association identity.
    pub ssid: Option<String>,
    /// Cached signal percentage `0..=100` when connected and readable.
    pub signal: Option<u8>,
    /// True when all rfkill-managed radios are blocked (airplane mode).
    pub airplane_mode: bool,
    /// True when Wi-Fi is soft- or hard-blocked by rfkill.
    pub rfkill_blocked: bool,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BluetoothPower {
    #[default]
    Unknown,
    Unavailable,
    Off,
    On,
}

/// One display-only projection of the freshness-filtered SystemStatus
/// snapshot. Power and connection are independent, and neither grants writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BluetoothReadback {
    power: BluetoothPower,
    connected: bool,
    pending: bool,
}

impl BluetoothReadback {
    pub(crate) fn checked(self) -> Option<bool> {
        match self.power {
            BluetoothPower::On => Some(true),
            BluetoothPower::Off => Some(false),
            BluetoothPower::Unknown | BluetoothPower::Unavailable => None,
        }
    }

    pub(crate) fn unavailable(self) -> bool { self.power == BluetoothPower::Unavailable }
    pub(crate) fn pending(self) -> bool { self.pending }

    fn header(self) -> (bool, bool) {
        (self.power == BluetoothPower::On, self.connected)
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bluetooth {
    pub power: BluetoothPower,
    /// Connected peripheral display names (sanitized, deduplicated, bounded).
    pub connected_devices: Vec<String>,
}

impl Bluetooth {
    #[allow(dead_code)]
    pub(crate) fn connected_count(&self) -> usize {
        self.connected_devices.len()
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Health {
    pub battery: Battery,
    pub wifi: Wifi,
    pub wifi_details: WifiDetails,
    pub bluetooth: Bluetooth,
}

impl Health {
    #[cfg(test)]
    pub fn apply(&self, status: &mut SystemStatus) {
        self.clone().apply_owned(status);
    }

    pub(super) fn apply_owned(self, status: &mut SystemStatus) {
        status.battery_percent = match self.battery {
            Battery::Present { percent, .. } => percent,
            _ => None,
        };
        status.battery_charging = self.battery.is_plugged_charging();
        status.health = self;
    }

    pub(super) fn clear_wifi(&mut self, wifi: Wifi) {
        self.wifi = wifi;
        self.wifi_details = WifiDetails::default();
    }

    pub(super) fn clear_bluetooth(&mut self, power: BluetoothPower) {
        self.bluetooth.power = power;
        self.bluetooth.connected_devices.clear();
    }

    pub fn incomplete(&self) -> bool {
        matches!(
            self.battery,
            Battery::Unknown
                | Battery::Present { percent: None, .. }
                | Battery::Present { charge: Charge::Unknown, .. }
        ) || self.wifi == Wifi::Unknown
    }
}

impl Battery {
    fn alert(self) -> bool {
        matches!(self, Battery::Present { percent, details, .. }
            if details.fault || details.low || percent.is_some_and(|p| p <= 15))
    }

    // Only a known healthy pack permits skipping a hidden link poll. This is
    // not a new saver/power permission: loss, incomplete or low power merely
    // falls back to the original full snapshot and original safety checks.
    pub(super) fn permits_saver_link_cache(self) -> bool {
        matches!(self, Battery::Present { percent: Some(_),
            charge: Charge::Charging | Charge::Full | Charge::Stopped | Charge::Discharging, .. })
            && !self.alert()
    }
}

impl Battery {
    pub(crate) fn ui_detail(self, phase: Option<Charge>, low: Option<bool>) -> String {
        match self {
            Battery::Unknown => t!("Battery unavailable").into(),
            Battery::Absent => t!("No system battery").into(),
            Battery::Present { percent, charge: original_charge, details } => {
                let charge = phase.unwrap_or(original_charge);
                let percent = percent.filter(|&p| p <= 100);
                let state = match charge {
                    Charge::Charging => t!("Charging"),
                    Charge::Full => t!("Fully charged"),
                    Charge::Stopped => t!("Not charging"),
                    Charge::Discharging => t!("Discharging"),
                    Charge::Unknown => t!("Charge status unknown"),
                };
                let level = percent.map_or_else(|| t!("Level unknown").to_string(), |p| format!("{p}%"));
                let mut text = format!("{level} · {state}");
                if details.fault {
                    text.push_str(" · ");
                    text.push_str(t!("Battery fault"));
                } else {
                    if low.unwrap_or_else(|| self.alert()) {
                        text.push_str(" · ");
                        text.push_str(t!("Low battery"));
                    }
                    if let Some(seconds) = details.seconds.filter(|_| phase.is_none() || (charge == original_charge && matches!(charge, Charge::Charging | Charge::Discharging))) {
                        let estimate = match (charge, seconds < 60) {
                            (Charge::Charging, true) => t!("Full in under a minute").to_string(),
                            (_, true) => t!("Under a minute left").to_string(),
                            (Charge::Charging, false) => t!("Full in about {time}", time = t!("{n} min", n = (seconds + 30) / 60)),
                            (_, false) => t!("About {time} left", time = t!("{n} min", n = (seconds + 30) / 60)),
                        };
                        text.push_str(" · ");
                        text.push_str(&estimate);
                    }
                }
                if !details.fault
                    && let Some(mw) = details.display_mw(charge)
                {
                    text.push_str(&format!(" · {:.1} W", mw as f32 / 1000.0));
                }
                if let Some(temp) = details.tenths {
                    text.push_str(&format!(" · {:.1} °C", f32::from(temp) / 10.0));
                }
                text
            }
        }
    }

}

fn header_radio_pending_notice(wifi_pending: bool, bluetooth_pending: bool) -> Option<String> {
    if wifi_pending {
        Some(t!("Wi-Fi operation pending").into())
    } else if bluetooth_pending {
        Some(format!("{} · {}", t!("Bluetooth"), t!("Operation pending")))
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn m43g_header_radio_notice_names_bluetooth_without_overriding_wifi() {
    let bluetooth = format!("{} · {}", t!("Bluetooth"), t!("Operation pending"));
    assert_eq!(
        header_radio_pending_notice(false, true).as_deref(),
        Some(bluetooth.as_str()),
    );
    for bluetooth_pending in [false, true] {
        assert_eq!(
            header_radio_pending_notice(true, bluetooth_pending).as_deref(),
            Some(t!("Wi-Fi operation pending")),
        );
    }
    assert_eq!(header_radio_pending_notice(false, false), None);
    let mut status = SystemStatus::default();
    status.controls.radios.bluetooth = super::controls::RadioState::On;
    assert_eq!(status.header_radio_notice(), None);
    assert_eq!(status.header_bluetooth_readback(), (true, false));
}

impl SystemStatus {
    pub(crate) fn battery_alert(&self) -> bool {
        self.health.battery.alert()
    }

    /// Discharge direction from the selected pack; not inferred from level or AC power.
    pub(crate) fn battery_discharge_direction(&self) -> Option<bool> {
        match self.health.battery {
            Battery::Present {
                charge: Charge::Discharging,
                ..
            } => Some(true),
            Battery::Present {
                charge: Charge::Charging | Charge::Full | Charge::Stopped,
                ..
            } => Some(false),
            Battery::Present {
                charge: Charge::Unknown,
                ..
            }
            | Battery::Unknown
            | Battery::Absent => None,
        }
    }

    /// The low-battery guard needs proof of a new non-discharge cycle, not
    /// the broad direction used by the other power policies. A stopped pack
    /// may simply be between reads (including while AC is still disconnected).
    /// Contradictory charge/full with an explicit offline supply is likewise
    /// not proof of recovery. Preserve the original discharge and charge
    /// evidence when it is known; missing AC alone does not negate a charge.
    pub(crate) fn battery_alert_discharge_direction(&self) -> Option<bool> {
        match self.health.battery {
            Battery::Present { charge: Charge::Discharging, .. } => Some(true),
            Battery::Present { charge: Charge::Charging | Charge::Full, details, .. }
                if details.vpower_ac != Some(false) => Some(false),
            _ => None,
        }
    }

    /// Returns `true` when the system battery is explicitly discharging.
    pub(crate) fn battery_discharging(&self) -> bool {
        self.battery_discharge_direction() == Some(true)
    }

    /// Best-effort AC vs battery power source classification from live battery telemetry.
    pub(crate) fn on_ac_power(&self) -> Option<bool> {
        match self.health.battery {
            Battery::Present { details: Details { vpower_ac: Some(ac), .. }, .. } => Some(ac),
            Battery::Absent => Some(true),
            Battery::Present {
                charge: Charge::Charging | Charge::Full | Charge::Stopped,
                ..
            } => Some(true),
            Battery::Present {
                charge: Charge::Discharging,
                ..
            } => Some(false),
            Battery::Unknown | Battery::Present { charge: Charge::Unknown, .. } => None,
        }
    }

    /// Uncertain telemetry never resembles a full or actively charging pack.
    pub(crate) fn battery_badge(&self, bolt: &str) -> Option<String> {
        let (pct, charge) = match self.health.battery {
            Battery::Absent => return None,
            Battery::Unknown => return Some("—%".into()),
            Battery::Present { percent, charge, .. } => (percent, charge),
        };
        let level = pct.map_or_else(|| "—%".into(), |v| format!("{v}%"));
        let plugged_charging = self.health.battery.is_plugged_charging();
        if let Battery::Present { details, .. } = self.health.battery
            && (details.fault || (details.low && !plugged_charging))
        {
            return Some(format!("! {level}"));
        }
        Some(match charge {
            _ if plugged_charging => format!("{bolt} {level}"),
            Charge::Unknown if pct.is_some() => format!("{level} ?"),
            _ => level,
        })
    }

    pub(crate) fn battery_detail(&self) -> String {
        self.health.battery.ui_detail(None, None)
    }

    pub(crate) fn header_wifi_readback(&self)->(Option<u8>,bool) {
        (self.health.wifi_details.signal.filter(|_| self.visible_wifi_link() == Wifi::Connected),
            self.wifi_known_disconnected())
    }
    pub(crate) fn header_bluetooth_readback(&self)->(bool,bool) {
        self.bluetooth_readback().header()
    }

    /// Distinguish an observed, plugged-in Full state from Charging without
    /// starting another read or deriving charge state from the percentage.
    pub(crate) fn header_battery_full(&self) -> bool {
        matches!(self.health.battery, Battery::Present { charge: Charge::Full, .. })
            && self.health.battery.is_plugged_charging()
    }

    /// Short, non-identifying radio status for native chrome. Passive discovery
    /// and ordinary reads never imply a pending user operation; unknown query
    /// results are not proof of disconnected/disabled hardware.
    pub(crate) fn header_radio_notice(&self) -> Option<String> {
        use super::controls::RadioError;
        if let Some(notice) = header_radio_pending_notice(
            self.controls.wifi_read_pending(),
            self.controls.bluetooth_read_pending(),
        ) {
            Some(notice)
        } else if self.controls.radio_error!=RadioError::None {
            Some(format!("{} · {}",t!("Radio"),t!("Unavailable")))
        } else if self.visible_wifi_link() == Wifi::Connecting {
            Some(format!("{} · {}",t!("Wi-Fi"),t!("Connecting…")))
        } else { None }
    }

    pub(crate) fn wifi_detail(&self) -> String {
        // A cached association is not proof that the user's current change
        // succeeded. Suppress stale SSID/signal for real writes, but not for
        // discovery or ordinary refreshes of independently fresh observations.
        let pending = self.controls.wifi_read_pending();
        let label = if pending {
            t!("Wi-Fi operation pending").to_string()
        } else { match self.visible_wifi_link() {
            // Keep whitespace-only names in the link identity, not in the UI label.
            Wifi::Connected => match (
                self.health.wifi_details.ssid.as_deref().filter(|ssid| !ssid.trim().is_empty()),
                self.health.wifi_details.signal,
            ) {
                (Some(ssid), Some(signal)) => format!("{} · {ssid} ({signal}%)", t!("Connected")),
                (Some(ssid), None) => format!("{} · {ssid}", t!("Connected")),
                (None, Some(signal)) => format!("{} ({signal}%)", t!("Connected")),
                (None, None) => format!("{} · {}",t!("Connected"),t!("Unknown")),
            },
            Wifi::Disconnected => t!("Disconnected").into(),
            Wifi::Connecting => t!("Connecting…").into(),
            Wifi::Blocked => t!("Off").into(),
            Wifi::Unavailable => t!("Adapter unavailable").into(),
            Wifi::Unknown => t!("Unknown").into(),
        } };
        super::net_diag::default_network_details::with_system_proxy_hint(label)
    }

    pub(crate) fn effective_bluetooth_power(&self) -> BluetoothPower {
        if self.controls.unavailable {
            return BluetoothPower::Unavailable;
        }
        if self.controls.bluetooth_read_pending() {
            return BluetoothPower::Unknown;
        }
        match self.controls.radios.bluetooth {
            super::controls::RadioState::On => BluetoothPower::On,
            super::controls::RadioState::Off => BluetoothPower::Off,
            super::controls::RadioState::Unavailable => BluetoothPower::Unavailable,
            super::controls::RadioState::Unknown => self.health.bluetooth.power,
        }
    }

    pub(crate) fn bluetooth_readback(&self) -> BluetoothReadback {
        // SystemMonitor::cached_at already reconciles radio and independent
        // health observations, cutovers, expiry and resume. No second probe,
        // no cache renewal, and do not mask Bluetooth for audio-only loading.
        let power = self.effective_bluetooth_power();
        BluetoothReadback {
            power,
            connected: power == BluetoothPower::On && self.health.bluetooth.power == BluetoothPower::On
                && self.health.bluetooth.connected_count() != 0,
            pending: self.controls.bluetooth_read_pending(),
        }
    }

    pub(crate) fn bluetooth_detail(&self) -> String {
        let readback = self.bluetooth_readback();
        if readback.pending() {
            return t!("Operation pending").into();
        }
        match readback.power {
            BluetoothPower::On if !readback.connected => t!("On").into(),
            BluetoothPower::On => {
                let devices = &self.health.bluetooth.connected_devices;
                match devices.as_slice() {
                    [] => t!("On").into(),
                    [single] => format!("{} · {single}", t!("Connected")),
                    [first, second] => format!("{} (2) · {first}, {second}", t!("Connected")),
                    [first, second, rest @ ..] => {
                        format!("{} ({}) · {first}, {second} +{}", t!("Connected"), devices.len(), rest.len())
                    }
                }
            }
            BluetoothPower::Off => t!("Off").into(),
            BluetoothPower::Unavailable => t!("Unavailable").into(),
            BluetoothPower::Unknown => t!("Unknown").into(),
        }
    }

    pub(crate) fn bluetooth_toggle_target(&self) -> Option<bool> {
        // Retain this existing command-side API. The QAM must in addition
        // check its original raw controls and busy/admission gates.
        match self.effective_bluetooth_power() {
            BluetoothPower::On => Some(false),
            BluetoothPower::Off => Some(true),
            BluetoothPower::Unavailable | BluetoothPower::Unknown => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn airplane_mode_detail(&self) -> String {
        match self.controls.radios.airplane_mode {
            super::controls::RadioState::On => t!("On").into(),
            super::controls::RadioState::Off => t!("Off").into(),
            super::controls::RadioState::Unavailable => t!("Unavailable").into(),
            super::controls::RadioState::Unknown => {
                if self.health.wifi_details.airplane_mode {
                    t!("On").into()
                } else if self.health.wifi != Wifi::Unknown || self.health.bluetooth.power != BluetoothPower::Unknown {
                    t!("Off").into()
                } else {
                    t!("Unknown").into()
                }
            }
        }
    }

    pub(crate) fn airplane_mode_is_on(&self) -> Option<bool> {
        match self.controls.radios.airplane_mode {
            super::controls::RadioState::On => Some(true),
            super::controls::RadioState::Off => Some(false),
            super::controls::RadioState::Unavailable => None,
            super::controls::RadioState::Unknown => {
                if self.health.wifi_details.airplane_mode {
                    Some(true)
                } else if self.health.wifi != Wifi::Unknown || self.health.bluetooth.power != BluetoothPower::Unknown {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    /// Non-blocking charging/remaining battery ETA in seconds from
    /// `/usr/libexec/armada/armada-steam-charging-eta`, falling back to sysfs
    /// `Details.seconds` when unavailable. Never blocks the UI thread.
    pub(crate) fn charging_eta_secs(&self, ctx: Option<&egui::Context>) -> Option<u32> {
        // A helper ETA cannot prove that an unobserved/expired pack is present.
        let Battery::Present { details, .. } = self.health.battery else {
            return None;
        };
        if details.fault {
            return None;
        }
        // Never spawn the optional helper for usable vpower, even when the
        // firmware currently has no ETA.
        if details.vpower_ac.is_some() {
            return details.seconds;
        }
        read_armada_charging_eta_async(ctx).or(details.seconds)
    }

    /// A connectivity glyph, not an estimate of signal strength or Internet access.
    pub(crate) fn paint_wifi(&self, p: &egui::Painter, right: egui::Pos2, s: f32, color: egui::Color32) -> f32 {
        use egui::{Shape, Stroke, vec2};
        let link = self.visible_wifi_link();
        if !matches!(link, Wifi::Connected | Wifi::Disconnected | Wifi::Blocked) {
            return 0.0;
        }
        let center = right + vec2(-12.0, 7.0) * s;
        let stroke = Stroke::new(2.0 * s, color);
        for radius in [7.0, 13.0] {
            let points = (0..=12)
                .map(|n| {
                    let a = -0.9 + 0.15 * n as f32;
                    center + vec2(a.sin(), -a.cos()) * radius * s
                })
                .collect();
            p.add(Shape::line(points, stroke));
        }
        p.circle_filled(center, 1.9 * s, color);
        if matches!(link, Wifi::Disconnected | Wifi::Blocked) {
            p.line_segment([center + vec2(-10.0, -16.0) * s, center + vec2(9.0, 1.0) * s], stroke);
        }
        24.0 * s
    }
}

fn sanitize_label(raw: &str, max_chars: usize) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(max_chars)
        .collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

// Unlike a Bluetooth friendly name, an nmcli SSID is also compared for
// association changes. Leading and trailing whitespace is significant.
fn sanitize_wifi_ssid(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{061c}' | '\u{200e}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn unescape_nmcli_terse(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_mac_address(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 17
        && bytes.iter().enumerate().all(|(i, &b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RfkillState {
    #[default]
    None,
    Unblocked,
    SoftBlocked,
    HardBlocked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RfkillSummary {
    wifi: RfkillState,
    bluetooth: RfkillState,
    any: bool,
    any_unblocked: bool,
}

fn merge_rfkill_slot(slot: &mut RfkillState, soft_blocked: bool, hard_blocked: bool) {
    let next = if hard_blocked {
        RfkillState::HardBlocked
    } else if soft_blocked {
        RfkillState::SoftBlocked
    } else {
        RfkillState::Unblocked
    };
    *slot = match (*slot, next) {
        (RfkillState::Unblocked, _) | (_, RfkillState::Unblocked) => RfkillState::Unblocked,
        (RfkillState::SoftBlocked, _) | (_, RfkillState::SoftBlocked) => RfkillState::SoftBlocked,
        (RfkillState::HardBlocked, _) | (_, RfkillState::HardBlocked) => RfkillState::HardBlocked,
        _ => RfkillState::None,
    };
}

fn parse_rfkill_summary(text: &str) -> Option<RfkillSummary> {
    let mut out = RfkillSummary::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let kind = parts.next()?.to_ascii_lowercase();
        let soft = match parts.next()?.to_ascii_lowercase().as_str() {
            "blocked" => true,
            "unblocked" => false,
            _ => return None,
        };
        let hard = match parts.next()?.to_ascii_lowercase().as_str() {
            "blocked" => true,
            "unblocked" => false,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        out.any = true;
        if !soft && !hard {
            out.any_unblocked = true;
        }
        match kind.as_str() {
            "wlan" | "wifi" => merge_rfkill_slot(&mut out.wifi, soft, hard),
            "bluetooth" => merge_rfkill_slot(&mut out.bluetooth, soft, hard),
            _ => {}
        }
    }
    Some(out)
}

// Only TYPE and STATE. Read-only device status query; never scans or mutates profiles.
pub(super) fn wifi(text: &str) -> Wifi {
    let mut result = Wifi::Unknown;
    for row in text.lines() {
        let Some(("wifi", state)) = row.trim().split_once(':') else { continue };
        match state {
            "connected" | "connected (externally)" => return Wifi::Connected,
            "connecting" => result = Wifi::Connecting,
            value if value.starts_with("connecting (") => result = Wifi::Connecting,
            "disconnected" if result != Wifi::Connecting => result = Wifi::Disconnected,
            "unavailable" if result == Wifi::Unknown => result = Wifi::Unavailable,
            _ => {}
        }
    }
    result
}

/// Parse cached active SSID and signal from `nmcli -t -f ACTIVE,SSID,SIGNAL dev wifi list --rescan no`.
pub(super) fn parse_active_wifi(text: &str) -> (Option<String>, Option<u8>) {
    let mut best: Option<(Option<String>, Option<u8>)> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("yes:") else { continue };
        let Some((raw_ssid, raw_signal)) = rest.rsplit_once(':') else { continue };
        let ssid = sanitize_wifi_ssid(&unescape_nmcli_terse(raw_ssid));
        let signal = raw_signal.trim().parse::<u8>().ok().filter(|&s| s <= 100);
        match &best {
            None => best = Some((ssid, signal)),
            Some((_, prev_sig)) if signal > *prev_sig => best = Some((ssid, signal)),
            _ => {}
        }
    }
    best.unwrap_or((None, None))
}

/// Isolated Wi-Fi telemetry only. Identical status/cache-only queries to the
/// ordinary Health provider; never request a scan or query another subsystem.
pub(super) fn read_live_wifi(mut command: impl FnMut(&str, &[&str]) -> Option<String>) -> (Wifi, WifiDetails) {
    let status = command("/usr/bin/nmcli", &["--wait", "1", "--colors", "no", "-t", "-f", "TYPE,STATE", "device", "status"]);
    let link = status.as_deref().map(wifi).unwrap_or_default();
    let active = (link == Wifi::Connected).then(|| command("/usr/bin/nmcli",
        &["--wait", "1", "--colors", "no", "-t", "-f", "ACTIVE,SSID,SIGNAL", "dev", "wifi", "list", "--rescan", "no"])).flatten();
    let rfkill = (!matches!(link, Wifi::Connected | Wifi::Connecting))
        .then(|| command("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"])).flatten();
    resolve_wifi(status.as_deref(), rfkill.as_deref(), active.as_deref())
}

// An unrelated rfkill row is not evidence that the Wi-Fi adapter is absent.
// Require a successful, nonempty device inventory with no Wi-Fi entry at all;
// an unfamiliar Wi-Fi state is still a Wi-Fi device, not a known disconnect.
fn nm_inventory_excludes_wifi(text: &str) -> bool {
    let mut rows = text.lines().map(str::trim).filter(|line| !line.is_empty()).peekable();
    rows.peek().is_some() && rows.all(|row| {
        row.split_once(':').is_some_and(|(kind, state)| {
            !kind.is_empty() && kind != "wifi" && !state.is_empty() && !state.contains(':')
        })
    })
}

/// Combine read-only `nmcli` status, optional `rfkill`, and optional cached
/// active AP info to distinguish connected (with SSID/signal), connecting,
/// disconnected, rfkill/airplane blocked, adapter unavailable, and telemetry
/// unavailable (`Wifi::Unknown`).
pub(super) fn resolve_wifi(
    nm_status: Option<&str>,
    rfkill: Option<&str>,
    active_wifi: Option<&str>,
) -> (Wifi, WifiDetails) {
    let nm = nm_status.map(wifi).unwrap_or(Wifi::Unknown);
    if nm == Wifi::Connected {
        let (ssid, signal) = active_wifi.map(parse_active_wifi).unwrap_or((None, None));
        return (Wifi::Connected, WifiDetails { ssid, signal, airplane_mode: false, rfkill_blocked: false });
    }
    if nm == Wifi::Connecting {
        return (Wifi::Connecting, WifiDetails::default());
    }
    if let Some(rf) = rfkill.and_then(parse_rfkill_summary) {
        let airplane_mode = rf.any && !rf.any_unblocked;
        match rf.wifi {
            RfkillState::HardBlocked => {
                return (
                    Wifi::Unavailable,
                    WifiDetails { ssid: None, signal: None, airplane_mode, rfkill_blocked: true },
                );
            }
            RfkillState::SoftBlocked => {
                return (
                    Wifi::Blocked,
                    WifiDetails { ssid: None, signal: None, airplane_mode, rfkill_blocked: true },
                );
            }
            RfkillState::None if rf.any && nm == Wifi::Unknown
                && nm_status.is_some_and(nm_inventory_excludes_wifi) => {
                return (Wifi::Unavailable, WifiDetails::default());
            }
            RfkillState::Unblocked | RfkillState::None => {}
        }
    }
    (nm, WifiDetails::default())
}

#[cfg(test)]
mod m42i_radio_readout_tests {
    use super::*;

    // Replay the real provider, with responses only for the original passive commands.
    fn sample(status: Option<&str>, rf: Option<&str>, active: Option<&str>) -> (Wifi, WifiDetails) {
        let mut calls = Vec::new();
        let result = read_live_wifi(|tool, args| {
            calls.push(tool.to_owned());
            match (tool, args) {
                ("/usr/bin/nmcli", ["--wait", "1", "--colors", "no", "-t", "-f",
                    "TYPE,STATE", "device", "status"]) => status.map(str::to_owned),
                ("/usr/bin/nmcli", ["--wait", "1", "--colors", "no", "-t", "-f",
                    "ACTIVE,SSID,SIGNAL", "dev", "wifi", "list", "--rescan", "no"]) => active.map(str::to_owned),
                ("rfkill", ["-n", "-o", "TYPE,SOFT,HARD"]) => rf.map(str::to_owned),
                _ => panic!("unexpected command in passive Wi-Fi readback"),
            }
        });
        assert_eq!(calls.len(), 2);
        result
    }

    #[test]
    fn m42i_radio_missing_nm_inventory_is_not_disconnected() {
        let other_radio = Some("bluetooth unblocked unblocked");
        let mut sys = SystemStatus::default();
        for status in [None, Some(""), Some("wifi:unmanaged"), Some("malformed"),
            Some("ethernet:connected\nwifi:unmanaged"), Some("ethernet:connected\nwifi:")] {
            (sys.health.wifi, sys.health.wifi_details) = sample(status, other_radio, None);
            assert_eq!(sys.health.wifi, Wifi::Unknown, "{status:?}");
            assert_eq!(sys.header_wifi_association(), (None, false));
            assert_eq!(sys.header_wifi_readback(), (None, false));
        }
        // Preserve corroborated absence, a real disconnect, and a WLAN hardware block.
        for (status, rf, expected) in [
            (Some("ethernet:connected\nloopback:connected (externally)"), other_radio, Wifi::Unavailable),
            (Some("wifi:disconnected"), other_radio, Wifi::Disconnected),
            (None, Some("wlan unblocked blocked"), Wifi::Unavailable),
        ] {
            (sys.health.wifi, sys.health.wifi_details) = sample(status, rf, None);
            assert_eq!(sys.health.wifi, expected);
            assert_eq!(sys.header_wifi_association(), (Some(false), false));
            assert_eq!(sys.header_wifi_readback(), (None, true));
        }
    }

    #[test]
    fn m42i_radio_link_without_a_current_ap_measurement_borrows_no_strength() {
        let mut sys = SystemStatus::default();
        for (active, name, strength) in [
            (Some("yes:First:81"), Some("First"), Some(81)),
            (Some("no:First:81\nyes:Second:--"), Some("Second"), None),
            (None, None, None),
            (Some("no:First:81\nyes:Second:23"), Some("Second"), Some(23)),
        ] {
            (sys.health.wifi, sys.health.wifi_details) =
                sample(Some("wifi:connected"), None, active);
            assert_eq!(sys.health.wifi_details.ssid.as_deref(), name);
            assert_eq!(sys.header_wifi_association(), (Some(true), false));
            assert_eq!(sys.header_wifi_readback(), (strength, false));
        }
    }
}

pub(super) fn parse_bluetooth_power(text: &str) -> BluetoothPower {
    let cleaned = strip_ansi(text);
    if cleaned.lines().any(|l| l.trim().eq_ignore_ascii_case("no default controller available")) {
        return BluetoothPower::Unavailable;
    }
    let mut powered = None;
    for line in cleaned.lines() {
        let Some(val) = line.trim().strip_prefix("Powered:") else { continue };
        let next = match val.trim() {
            "yes" => BluetoothPower::On,
            "no" => BluetoothPower::Off,
            _ => return BluetoothPower::Unknown,
        };
        if powered.is_some_and(|prev| prev != next) {
            return BluetoothPower::Unknown;
        }
        powered = Some(next);
    }
    powered.unwrap_or(BluetoothPower::Unknown)
}

pub(super) fn parse_bluetooth_connected(text: &str) -> Vec<String> {
    let cleaned = strip_ansi(text);
    let mut seen_macs = std::collections::HashSet::new();
    let mut devices = Vec::new();
    for line in cleaned.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Device ") else { continue };
        let (mac, raw_name) = match rest.split_once(' ') {
            Some((m, n)) => (m, n),
            None => (rest, ""),
        };
        if !is_mac_address(mac) {
            continue;
        }
        if !seen_macs.insert(mac.to_ascii_uppercase()) {
            continue;
        }
        let name = sanitize_label(raw_name, 64).unwrap_or_else(|| mac.to_ascii_uppercase());
        devices.push(name);
        if devices.len() >= 32 {
            break;
        }
    }
    devices
}

pub(super) fn resolve_bluetooth_power(bt_show: Option<&str>, rfkill: Option<&str>) -> BluetoothPower {
    let rf = rfkill.and_then(parse_rfkill_summary);
    let bt_ctrl = bt_show.map(parse_bluetooth_power).unwrap_or(BluetoothPower::Unknown);
    match (rf.map(|r| r.bluetooth), bt_ctrl) {
        (Some(RfkillState::HardBlocked), _) => BluetoothPower::Unavailable,
        (Some(RfkillState::SoftBlocked), _) => BluetoothPower::Off,
        (_, state @ (BluetoothPower::On | BluetoothPower::Off | BluetoothPower::Unavailable)) => state,
        (Some(RfkillState::None), BluetoothPower::Unknown) if rf.is_some_and(|r| r.any) => {
            BluetoothPower::Unavailable
        }
        _ => BluetoothPower::Unknown,
    }
}

/// Independent cached BlueZ/RF read; no Wi-Fi query, discovery, power
/// request or audio-device mutation. A missed device list never fabricates it.
pub(super) fn read_live_bluetooth(mut command: impl FnMut(&str, &[&str]) -> Option<String>) -> Bluetooth {
    let show = command("bluetoothctl", &["show"]);
    let rfkill = command("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"]);
    let power = resolve_bluetooth_power(show.as_deref(), rfkill.as_deref());
    let devices = (power == BluetoothPower::On)
        .then(|| command("bluetoothctl", &["devices", "Connected"])).flatten();
    resolve_bluetooth(show.as_deref(), rfkill.as_deref(), devices.as_deref())
}

pub(super) fn resolve_bluetooth(
    bt_show: Option<&str>,
    rfkill: Option<&str>,
    bt_connected: Option<&str>,
) -> Bluetooth {
    let power = resolve_bluetooth_power(bt_show, rfkill);
    let connected_devices = if power == BluetoothPower::On {
        bt_connected.map(parse_bluetooth_connected).unwrap_or_default()
    } else {
        Vec::new()
    };
    Bluetooth { power, connected_devices }
}

fn percent<'a>(get: &impl Fn(&str) -> Option<&'a str>) -> Option<u8> {
    if let Some(pct) = get("CAPACITY").and_then(|s| s.parse::<u8>().ok()).filter(|p| *p <= 100) {
        return Some(pct);
    }
    for (now, full, empty) in [
        ("ENERGY_NOW", "ENERGY_FULL", "ENERGY_EMPTY"),
        ("CHARGE_NOW", "CHARGE_FULL", "CHARGE_EMPTY"),
    ] {
        let num = |s: &str| get(s)?.parse::<u64>().ok().map(u128::from);
        let bottom = if get(empty).is_none() { Some(0) } else { num(empty) };
        if let (Some(n), Some(d), Some(b)) = (num(now), num(full), bottom)
            && b <= n && n <= d && b < d
        {
            let span = d - b;
            return Some(((100 * (n - b) + span / 2) / span) as u8);
        }
    }
    None
}

impl Battery {
    /// Plugged-in active charge or full-charge state used for the green `#59BF40`
    /// battery indicator (matching SteamOS). Excludes `Charge::Full` if `/run/vpower`
    /// explicitly reports AC offline (`vpower_ac == Some(false)`).
    pub(crate) fn is_plugged_charging(self) -> bool {
        matches!(
            self,
            Self::Present { charge: Charge::Charging, .. }
                | Self::Present {
                    charge: Charge::Full,
                    details: Details { vpower_ac: None | Some(true), .. },
                    ..
                }
        )
    }

    fn pack_readout(self) -> PackReadout {
        let Self::Present { charge, details, .. } = self else { return PackReadout::default(); };
        let charging = match charge {
            Charge::Charging => Some(true),
            Charge::Discharging => Some(false),
            _ => None,
        };
        PackReadout::new(details.power_mw.and_then(watts_mw).filter(|_| !details.fault), details.tenths, charging, details.vpower_ac)
            .with_ac_input(details.ac_input_mw.and_then(watts_mw).filter(|_| !details.fault && details.vpower_ac != Some(false)),
                matches!(charge, Charge::Full | Charge::Stopped))
    }
}

// Aggregate utilization, not one-core process usage. Linux guest ticks are
// already included in user/nice. Keep counters as integers through subtraction.
fn cpu_ticks(line: &str) -> Option<[u64; 8]> {
    let mut row = line.split_ascii_whitespace();
    if row.next()? != "cpu" { return None; }
    let mut ticks = [0; 8];
    for value in &mut ticks { *value = row.next()?.parse().ok()?; }
    Some(ticks)
}

fn bounded_percent(value: f64) -> Option<f64> {
    (0.0..=100.0).contains(&value).then_some(value)
}

fn cpu_load(previous: [u64; 8], now: [u64; 8]) -> Option<f64> {
    let mut total = 0u64;
    let mut busy = 0u64;
    for (i, (new, old)) in now.into_iter().zip(previous).enumerate() {
        let delta = new.checked_sub(old)?;
        total = total.checked_add(delta)?;
        if i != 3 && i != 4 { busy = busy.checked_add(delta)?; }
    }
    if total == 0 { return None; }
    bounded_percent(100.0 * (busy as f64 / total as f64))
}

fn gpu_load(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if let Some(percent) = raw.strip_suffix('%') {
        return bounded_percent(percent.trim().parse().ok()?);
    }
    let mut fields = raw.split_ascii_whitespace();
    let first = fields.next()?;
    let Some(second) = fields.next() else { return bounded_percent(first.parse().ok()?); };
    let busy: u64 = first.parse().ok()?;
    let total: u64 = second.parse().ok()?;
    if fields.next().is_some() || total == 0 || busy > total { return None; }
    bounded_percent(100.0 * (busy as f64 / total as f64))
}

const HOST_LOAD_MAX_AGE: Duration = Duration::from_secs(30);

fn sample_age(now: Instant, started: Instant, limit: Duration) -> Option<Duration> {
    now.checked_duration_since(started).filter(|age| *age <= limit)
}

// Instant on this host need not include suspended time. Keep the source
// observation and CPU delta baseline scoped to the existing wake generation.
#[derive(Clone, Copy)]
struct HostReadStamp {
    started: Instant,
    wake_epoch: u64,
}

impl HostReadStamp {
    #[cfg(not(test))]
    fn begin() -> Self {
        let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
        Self { started: Instant::now(), wake_epoch }
    }

    fn age(self, now: Instant, wake_epoch: u64, limit: Duration) -> Option<Duration> {
        if self.wake_epoch != wake_epoch {
            return None;
        }
        sample_age(now, self.started, limit)
    }

    fn can_publish(
        self,
        previous: Option<Self>,
        now: Instant,
        wake_epoch: u64,
        limit: Duration,
    ) -> bool {
        self.age(now, wake_epoch, limit).is_some()
            && previous.is_none_or(|last| last.wake_epoch != wake_epoch || last.started < self.started)
    }
}

#[derive(Default)]
struct HostLoad {
    last: Option<HostReadStamp>,
    ticks: Option<[u64; 8]>,
    percent: (Option<f64>, Option<f64>),
}

impl HostLoad {
    fn update(&mut self, stamp: HostReadStamp, cpu: Option<[u64; 8]>, gpu: Option<f64>) {
        let fresh = self.last.and_then(|last| last.age(stamp.started, stamp.wake_epoch, HOST_LOAD_MAX_AGE))
            .is_some_and(|age| !age.is_zero());
        let load = self.ticks.zip(cpu).filter(|_| fresh).and_then(|(a, b)| cpu_load(a, b));
        self.ticks = cpu;
        self.last = Some(stamp);
        self.percent = (load, gpu.and_then(bounded_percent));
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn at(&self, now: Instant, wake_epoch: u64) -> (Option<f64>, Option<f64>) {
        self.last.and_then(|stamp| stamp.age(now, wake_epoch, HOST_LOAD_MAX_AGE))
            .map(|_| self.percent).unwrap_or_default()
    }
}

static HOST_LOAD: Mutex<HostLoad> = Mutex::new(HostLoad { last: None, ticks: None, percent: (None, None) });

const HOST_TEMPERATURE_MAX_AGE: Duration = Duration::from_secs(30);
type HostTemperaturePair = (Option<f32>, Option<f32>);

#[derive(Clone, Copy)]
struct HostTemperatureSample {
    stamp: HostReadStamp,
    celsius: HostTemperaturePair,
}

impl HostTemperatureSample {
    fn for_hud(self, now: Instant, wake_epoch: u64, managed_visible: bool) -> HostTemperaturePair {
        if managed_visible && self.stamp.age(now, wake_epoch, HOST_TEMPERATURE_MAX_AGE).is_some() {
            self.celsius
        } else {
            (None, None)
        }
    }
}

static HOST_TEMPERATURES: Mutex<Option<HostTemperatureSample>> = Mutex::new(None);

const HOST_HUD_SENSOR_MAX_AGE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct HostHudSensorSample {
    stamp: HostReadStamp,
    readout: HudSensorReadout,
}

impl HostHudSensorSample {
    fn at(self, now: Instant, wake_epoch: u64) -> Option<(HudSensorReadout, Duration)> {
        let age = self.stamp.age(now, wake_epoch, HOST_HUD_SENSOR_MAX_AGE)?;
        let remaining = HOST_HUD_SENSOR_MAX_AGE.checked_sub(age).filter(|left| !left.is_zero())?;
        Some((self.readout, remaining))
    }
}

static HOST_HUD_SENSORS: Mutex<Option<HostHudSensorSample>> = Mutex::new(None);

const HOST_HUD_MEMINFO_MAX_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy)]
struct HostHudRamSample {
    stamp: HostReadStamp,
    // Keep the pair from a single read. Missing samples also carry a stamp
    // so an older in-flight observation cannot restore a value.
    mib: Option<(u32, u32)>,
}

impl HostHudRamSample {
    fn at(self, now: Instant, wake_epoch: u64) -> Option<((u32, u32), Duration)> {
        let age = self.stamp.age(now, wake_epoch, HOST_HUD_SENSOR_MAX_AGE)?;
        let remaining = HOST_HUD_SENSOR_MAX_AGE.checked_sub(age).filter(|left| !left.is_zero())?;
        Some((self.mib?, remaining))
    }
}

static HOST_HUD_RAM: Mutex<Option<HostHudRamSample>> = Mutex::new(None);

fn host_ram_from_meminfo(text: &str) -> Option<(u32, u32)> {
    // Check the entire bounded observation, not only the first occurrences.
    // Linux names these units kB but emits KiB. Subtract before converting.
    if text.len() > HOST_HUD_MEMINFO_MAX_BYTES || !text.ends_with('\n') {
        return None;
    }
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else { continue };
        let slot = match name.trim_ascii() {
            "MemTotal" => &mut total,
            "MemAvailable" => &mut available,
            _ => continue,
        };
        if name != name.trim_ascii() || slot.is_some() {
            return None;
        }
        let mut tokens = value.split_ascii_whitespace();
        let number = tokens.next()?;
        if !ascii_digits(number) || tokens.next() != Some("kB") || tokens.next().is_some() {
            return None;
        }
        *slot = Some(number.parse::<u64>().ok()?);
    }
    let total_kib = total?;
    let used_kib = total_kib.checked_sub(available?)?;
    let total_mib = u32::try_from(total_kib / 1024).ok().filter(|total| *total != 0)?;
    let used_mib = u32::try_from(used_kib / 1024).ok()?;
    Some((used_mib, total_mib))
}

#[cfg(not(test))]
fn read_host_hud_ram() -> Option<(u32, u32)> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open("/proc/meminfo")
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take((HOST_HUD_MEMINFO_MAX_BYTES + 1) as u64).read_to_string(&mut text).ok()?;
    host_ram_from_meminfo(&text)
}

#[cfg(test)]
mod host_hud_ram_tests {
    use super::*;

    #[test]
    fn w52_meminfo_projects_one_exact_used_total_pair_and_keeps_zero() {
        assert_eq!(
            host_ram_from_meminfo("MemFree: 1 kB\nMemAvailable: 1026 kB\nMemTotal: 4097 kB\n"),
            Some((2, 4)),
        );
        assert_eq!(host_ram_from_meminfo("MemTotal: 16384 kB\nMemAvailable: 16384 kB\n"), Some((0, 16)));
        assert_eq!(host_ram_from_meminfo("MemAvailable: 0 kB\nMemTotal: 16384 kB\n"), Some((16, 16)));
    }

    #[test]
    fn w52_meminfo_rejects_missing_duplicate_invalid_and_truncated_observations() {
        for rejected in [
            "",
            "MemTotal: 2048 kB\nMemFree: 1024 kB\n",
            "MemAvailable: 1024 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: 1024 kB",
            "MemTotal: 2048 kB\nMemAvailable: 2049 kB\n",
            "MemTotal: 0 kB\nMemAvailable: 0 kB\n",
            "MemTotal: 1023 kB\nMemAvailable: 0 kB\n",
            "MemTotal: 4398046511104 kB\nMemAvailable: 0 kB\n",
            "MemTotal: 18446744073709551616 kB\nMemAvailable: 0 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: -1 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: +1 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: 1 KB\n",
            "MemTotal: 2048 kB\nMemAvailable: 1 kB extra\n",
            "MemTotal: 2048 kB\nMemAvailable: 1 kB\nMemTotal: 2048 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: 1 kB\nMemAvailable: 1 kB\n",
            "MemTotal: 2048 kB\nMemAvailable: 1 kB\nMemTotal: missing\n",
            "MemTotal: 2048 kB\nMemAvailable : 1 kB\n",
        ] {
            assert_eq!(host_ram_from_meminfo(rejected), None, "{rejected:?}");
        }
        let oversized = format!(
            "MemTotal: 2048 kB\nMemAvailable: 1024 kB\n{}",
            "MemFree: 1024 kB\n".repeat(HOST_HUD_MEMINFO_MAX_BYTES / 4),
        );
        assert_eq!(host_ram_from_meminfo(&oversized), None);
    }

    #[test]
    fn w52_host_ram_only_sample_retires_at_its_original_boundary_or_wake() {
        let now = Instant::now();
        let stamp = HostReadStamp { started: now, wake_epoch: 7 };
        let sample = HostHudRamSample { stamp, mib: Some((0, 16)) };
        let almost = now + HOST_HUD_SENSOR_MAX_AGE - Duration::from_millis(1);
        assert_eq!(sample.at(now, 7), Some(((0, 16), HOST_HUD_SENSOR_MAX_AGE)));
        assert_eq!(sample.at(almost, 7), Some(((0, 16), Duration::from_millis(1))));
        assert_eq!(sample.at(now + HOST_HUD_SENSOR_MAX_AGE, 7), None);
        assert_eq!(sample.at(now, 8), None);
        let later = now + Duration::from_millis(10);
        let missing = HostHudRamSample {
            stamp: HostReadStamp { started: later, wake_epoch: 7 },
            mib: None,
        };
        assert!(missing.stamp.can_publish(Some(stamp), later, 7, HOST_HUD_SENSOR_MAX_AGE));
        assert!(!stamp.can_publish(Some(missing.stamp), later, 7, HOST_HUD_SENSOR_MAX_AGE));
        assert_eq!(missing.at(later, 7), None);
    }
}

fn single_hud_tachometer(samples: &[u32], candidates: usize, complete: bool) -> Option<u32> {
    match (samples, candidates, complete) {
        ([rpm], 1, true) => Some(*rpm),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum OdinThermalDomain {
    Cpu,
    Gpu,
}

fn ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn odin_thermal_domain(kind: &str) -> Option<OdinThermalDomain> {
    // These are kernel thermal zone types, not class device numbers. Deliberately
    // exclude generic SoC, battery, shell, PMIC and untyped zones.
    if kind == "cpu-thermal"
        || kind.strip_prefix("cpuss-").is_some_and(ascii_digits)
        || kind
            .strip_prefix("cpu")
            .and_then(|suffix| suffix.strip_suffix("-thermal"))
            .is_some_and(ascii_digits)
    {
        Some(OdinThermalDomain::Cpu)
    } else if kind == "gpu-thermal" || kind.strip_prefix("gpuss-").is_some_and(ascii_digits) {
        Some(OdinThermalDomain::Gpu)
    } else {
        None
    }
}

fn odin_temperature_board(compatible: &[u8]) -> bool {
    // DT compatible is a NUL-terminated list, not a textual substring match.
    compatible.last() == Some(&0)
        && compatible.split(|byte| *byte == 0).any(|id| id == b"ayn,odin3")
        && compatible.split(|byte| *byte == 0).any(|id| id == b"qcom,sm8750")
}

fn odin_temperature_sensor(binding: &[u8]) -> Option<[u8; 8]> {
    // For SM8750, one thermal-sensors reference is a phandle and its sensor ID.
    // Keep both to prevent two labels from representing the same physical sensor.
    let key = <[u8; 8]>::try_from(binding).ok()?;
    let phandle = u32::from_be_bytes(key[..4].try_into().ok()?);
    (!matches!(phandle, 0 | u32::MAX)).then_some(key)
}

fn thermal_millidegrees(raw: &str) -> Option<i32> {
    let raw = raw.trim().parse::<i32>().ok()?;
    // Same plausible range as QAM's Linux mC collector; rejects zero and
    // driver sentinels as well as values accidentally supplied in degrees.
    (ODIN_HOST_TEMP_MIN_C * 1_000..=ODIN_HOST_TEMP_MAX_C * 1_000)
        .contains(&raw)
        .then_some(raw)
}

#[derive(Default)]
struct ThermalDomainReadings {
    kinds: std::collections::BTreeSet<String>,
    sensors: std::collections::BTreeSet<[u8; 8]>,
    peak_millidegrees: Option<i32>,
    invalid: bool,
}

impl ThermalDomainReadings {
    fn record(&mut self, kind: &str, binding: Option<&[u8]>, value: Option<&str>) {
        let distinct_kind = self.kinds.insert(kind.to_owned());
        let distinct_sensor = binding.and_then(odin_temperature_sensor)
            .is_some_and(|sensor| self.sensors.insert(sensor));
        match value.and_then(thermal_millidegrees) {
            Some(value) if distinct_kind && distinct_sensor => {
                // Explicitly combine the valid sensors in one domain, never across domains.
                self.peak_millidegrees = Some(self.peak_millidegrees.map_or(value, |old| old.max(value)));
            }
            _ => self.invalid = true,
        }
    }

    fn celsius(&self) -> Option<f32> {
        if self.invalid {
            return None;
        }
        self.peak_millidegrees.map(|value| value as f32 / 1_000.0)
    }
}

#[derive(Default)]
struct OdinThermalReadings {
    cpu: ThermalDomainReadings,
    gpu: ThermalDomainReadings,
}

impl OdinThermalReadings {
    fn record(&mut self, kind: &str, binding: Option<&[u8]>, value: Option<&str>) {
        match odin_thermal_domain(kind) {
            Some(OdinThermalDomain::Cpu) => &mut self.cpu,
            Some(OdinThermalDomain::Gpu) => &mut self.gpu,
            None => return,
        }
        .record(kind, binding, value);
    }

    fn celsius(&self) -> HostTemperaturePair {
        if !self.cpu.sensors.is_disjoint(&self.gpu.sensors) {
            return (None, None);
        }
        (self.cpu.celsius(), self.gpu.celsius())
    }
}

#[cfg(not(test))]
fn read_odin_host_temperatures() -> Option<HostTemperaturePair> {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    // Called only by the physical Odin system worker. All reads are bounded,
    // read-only sysfs attributes; there is no polling or I/O in the HUD.
    fn read_attribute(path: &Path, cap: usize) -> Option<Vec<u8>> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take((cap + 1) as u64).read_to_end(&mut bytes).ok()?;
        (!bytes.is_empty() && bytes.len() <= cap).then_some(bytes)
    }

    let tree = Path::new("/sys/firmware/devicetree/base");
    if !odin_temperature_board(&read_attribute(&tree.join("compatible"), 512)?) {
        return None;
    }

    let mut readings = OdinThermalReadings::default();
    for (index, entry) in fs::read_dir("/sys/class/thermal").ok()?.take(513).enumerate() {
        if index == 512 {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name();
        if !name.to_str()?.strip_prefix("thermal_zone").is_some_and(ascii_digits) {
            continue;
        }
        // Resolve exactly the kernel class link, not an unrelated filesystem.
        let zone = Path::new("/sys/devices/virtual/thermal").join(&name);
        if fs::canonicalize(entry.path()).ok()? != zone {
            return None;
        }
        let before = fs::metadata(&zone).ok()?;
        let type_path = zone.join("type");
        let raw_kind = read_attribute(&type_path, 64)?;
        let kind = std::str::from_utf8(&raw_kind).ok()?.trim_end_matches('\n');
        if odin_thermal_domain(kind).is_none() {
            continue;
        }

        let binding = read_attribute(&tree.join("thermal-zones").join(kind).join("thermal-sensors"), 8);
        let raw = binding.as_deref().and_then(odin_temperature_sensor)
            .and_then(|_| read_attribute(&zone.join("temp"), 24));
        // Hotplug/registration changes must not relabel a temperature.
        let unchanged = fs::canonicalize(entry.path()).ok().as_deref() == Some(zone.as_path())
            && fs::metadata(&zone).ok().is_some_and(|after| {
                (before.dev(), before.ino()) == (after.dev(), after.ino())
            })
            && read_attribute(&type_path, 64).as_deref() == Some(raw_kind.as_slice());
        let raw = raw.as_deref().filter(|_| unchanged).and_then(|raw| std::str::from_utf8(raw).ok());
        readings.record(kind, binding.as_deref(), raw);
    }
    Some(readings.celsius())
}

#[cfg(test)]
mod host_temperature_tests {
    use super::*;

    const TSENS0: [u8; 8] = [0, 0, 0, 8, 0, 0, 0, 0];
    const TSENS1: [u8; 8] = [0, 0, 0, 9, 0, 0, 0, 1];
    const TSENS2: [u8; 8] = [0, 0, 0, 8, 0, 0, 0, 1];

    #[test]
    fn w35_host_temperature_uses_two_typed_sensors_with_millidegree_units() {
        assert!(odin_temperature_board(b"ayn,odin3\0qcom,sm8750\0"));
        assert!(!odin_temperature_board(b"ayn,odin30\0qcom,sm8750\0"));
        assert!(!odin_temperature_board(b"ayn,odin3\0qcom,sm8650\0"));
        assert!(!odin_temperature_board(b"ayn,odin3\0qcom,sm8750"));
        assert_eq!(odin_temperature_sensor(&[0; 8]), None);
        assert_eq!(odin_temperature_sensor(&[0, 0, 0, 8]), None);
        let mut read = OdinThermalReadings::default();
        read.record("cpuss-0", Some(&TSENS0), Some("61000\n"));
        read.record("cpuss-1", Some(&TSENS2), Some("60000\n"));
        read.record("gpuss-0", Some(&TSENS1), Some("72000\n"));
        for kind in ["battery", "soc", "thermal_zone5", "cpu_load", "gpuss-fake"] {
            read.record(kind, Some(&TSENS1), Some("99000\n"));
        }
        assert_eq!(read.celsius(), (Some(61.0), Some(72.0)));
    }

    #[test]
    fn w35_host_temperature_unreadable_or_ambiguous_domains_fail_independently() {
        let mut read = OdinThermalReadings::default();
        read.record("cpuss-0", Some(&TSENS0), Some("61000"));
        read.record("cpuss-0", Some(&TSENS0), Some("62000"));
        read.record("gpuss-0", Some(&TSENS1), Some("72000"));
        assert_eq!(read.celsius(), (None, Some(72.0)));

        let mut read = OdinThermalReadings::default();
        read.record("cpuss-0", Some(&TSENS0), Some("61000"));
        read.record("gpuss-0", Some(&TSENS0), Some("72000"));
        assert_eq!(read.celsius(), (None, None));

        let mut read = OdinThermalReadings::default();
        read.record("cpuss-0", Some(&TSENS0), None);
        read.record("gpuss-0", None, Some("72000"));
        assert_eq!(read.celsius(), (None, None));
        for invalid in ["-273000", "0", "72", "NaN", "72000 73000", "150001"] {
            assert_eq!(thermal_millidegrees(invalid), None);
        }
        assert_eq!(thermal_millidegrees("1000"), Some(1_000));
        assert_eq!(thermal_millidegrees("150000"), Some(150_000));
        for unavailable in [None, Some(0.0), Some(f32::NAN), Some(150.1)] {
            assert_eq!(SystemStatus::valid_hud_host_temperature(unavailable), None);
        }
        assert_eq!(SystemStatus::valid_hud_host_temperature(Some(61.0)), Some(61.0));
    }

    #[test]
    fn w35_host_temperature_new_source_expires_and_leaving_game_hides_both() {
        let start = Instant::now();
        let old = HostTemperatureSample {
            stamp: HostReadStamp { started: start, wake_epoch: 0 },
            celsius: (Some(61.0), Some(72.0)),
        };
        assert_eq!(old.for_hud(start, 0, true), (Some(61.0), Some(72.0)));
        assert_eq!(old.for_hud(start, 0, false), (None, None));
        assert_eq!(old.for_hud(start + HOST_TEMPERATURE_MAX_AGE, 0, true), old.celsius);
        let next = start + Duration::from_secs(15);
        // A new scan replaces the whole sample. Unreadable CPU cannot borrow
        // the preceding scan's 61 C; GPU comes from the new typed source.
        let mut scan = OdinThermalReadings::default();
        scan.record("gpuss-1", Some(&TSENS1), Some("65000"));
        let replacement = HostTemperatureSample {
            stamp: HostReadStamp { started: next, wake_epoch: 0 },
            celsius: scan.celsius(),
        };
        assert_eq!(replacement.for_hud(next, 0, true), (None, Some(65.0)));
        assert_eq!(replacement.for_hud(start, 0, true), (None, None));
        assert_eq!(replacement.for_hud(next + HOST_TEMPERATURE_MAX_AGE + Duration::from_nanos(1), 0, true), (None, None));
        assert_eq!(replacement.for_hud(next, 0, false), (None, None));
    }
}

impl SystemStatus {
    /// CPU then GPU, in Celsius; copy only a fresh physical-host sample.
    /// The caller must prove that the supported managed game is visible.
    pub(crate) fn cached_host_temperatures(now: Instant, managed_visible: bool) -> (Option<f32>, Option<f32>) {
        if !managed_visible {
            return (None, None);
        }
        HOST_TEMPERATURES.try_lock().ok().and_then(|cached| *cached)
            .map(|sample| sample.for_hud(now, crate::odin_resume::recovery::global_wake_epoch(), managed_visible))
            .unwrap_or_default()
    }

    /// Context only: stale, mixed-window or unknown host samples never certify a flip.
    pub(crate) fn cached_host_load() -> (Option<f64>, Option<f64>) {
        let now = Instant::now();
        HOST_LOAD.try_lock().ok()
            .map(|load| load.at(now, crate::odin_resume::recovery::global_wake_epoch()))
            .unwrap_or_default()
    }

    /// Settings may display only these two public facts from the existing
    /// independently stamped host receipts. Do not expose other HUD fields.
    pub(crate) fn cached_device_facts(now: Instant, wake: u64)
        -> (Option<((u64, u64), Duration)>, Option<(u32, Duration)>)
    {
        let cpu = HOST_HUD_SENSORS.try_lock().ok().and_then(|guard| *guard)
            .and_then(|sample| sample.at(now, wake))
            .and_then(|(sensors, left)| Some((sensors.cpu_clock_hz?, left)));
        let ram = HOST_HUD_RAM.try_lock().ok().and_then(|guard| *guard)
            .and_then(|sample| sample.at(now, wake))
            .map(|((_, total_mib), left)| (total_mib, left));
        (cpu, ram)
    }

    /// Copy only the current physical worker receipt, without I/O or waiting.
    pub(crate) fn cached_hud_sensors() -> Option<(HudSensorReadout, Duration)> {
        HOST_HUD_SENSORS.try_lock().ok().and_then(|cached| *cached)
            .and_then(|sample| sample.at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch()))
    }

    /// The fresh host-wide pair, without a device read or waiting on the worker.
    #[cfg(not(test))]
    pub(crate) fn cached_hud_ram() -> Option<((u32, u32), Duration)> {
        HOST_HUD_RAM.try_lock().ok().and_then(|cached| *cached)
            .and_then(|sample| sample.at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch()))
    }

    /// Strict window; never bridge a reset, duplicate timestamp or suspend gap.
    /// Share W09.01's actual nearest-rank and millisecond rounding implementation.
    pub(crate) fn joined_interval_stats(times: &[u64]) -> Option<crate::odin_kwin::FrameTimePercentiles> {
        if !(3..=120).contains(&times.len()) || times[0] == 0 { return None; }
        let intervals: Option<Vec<_>> = times.windows(2).map(|pair| pair[1].checked_sub(pair[0])
            .filter(|ns| (1..=10_000_000_000).contains(ns))).collect();
        Some(crate::odin_kwin::FrameTimePercentiles::from_intervals_ns(&intervals?))
    }
}

#[cfg(not(test))]
fn update_host_load() {
    use std::io::BufRead;
    use std::os::unix::fs::OpenOptionsExt;
    // Only our existing physical Odin system worker reads these fixed files.
    // No subprocess, sleep, extra polling, or UI-thread I/O.
    if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
        || crate::odin_sway::drm_probe::virtual_session() {
        HOST_LOAD.lock().unwrap_or_else(|error| error.into_inner()).clear();
        *HOST_TEMPERATURES.lock().unwrap_or_else(|error| error.into_inner()) = None;
        *HOST_HUD_SENSORS.lock().unwrap_or_else(|error| error.into_inner()) = None;
        *HOST_HUD_RAM.lock().unwrap_or_else(|error| error.into_inner()) = None;
        return;
    }
    let line = |path: &str| -> Option<String> {
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path).ok()?;
        if !file.metadata().ok()?.is_file() { return None; }
        let mut value = String::new();
        std::io::BufReader::new(file.take(513)).read_line(&mut value).ok()?;
        (value.len() <= 512 && !value.is_empty()).then_some(value)
    };
    let stamp = HostReadStamp::begin();
    let cpu = line("/proc/stat").as_deref().and_then(cpu_ticks);
    let gpu = line("/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage").as_deref().and_then(gpu_load);
    {
        let mut load = HOST_LOAD.lock().unwrap_or_else(|error| error.into_inner());
        let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
        if stamp.can_publish(load.last, Instant::now(), wake_epoch, HOST_LOAD_MAX_AGE) {
            load.update(stamp, cpu, gpu);
        }
    }

    // Keep the original observation time across slow or unsuccessful reads.
    // Missing channels also carry a stamp so an older probe cannot revive them.
    let stamp = HostReadStamp::begin();
    let celsius = read_odin_host_temperatures().unwrap_or_default();
    let mut temperatures = HOST_TEMPERATURES.lock().unwrap_or_else(|error| error.into_inner());
    let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
    if stamp.can_publish(
        temperatures.as_ref().map(|last| last.stamp),
        Instant::now(),
        wake_epoch,
        HOST_TEMPERATURE_MAX_AGE,
    ) {
        *temperatures = Some(HostTemperatureSample { stamp, celsius });
    }
    drop(temperatures);

    // Reuse the bounded read-only tachometer source in this existing physical
    // worker. An unsuccessful/ambiguous read replaces the old receipt too.
    let stamp = HostReadStamp::begin();
    let fan = super::hardware_info::fan_sensor_readback();
    let readout = HudSensorReadout {
        fan_rpm: single_hud_tachometer(&fan.rpms, fan.candidates, fan.complete),
        gpu_clock_hz: super::armada_power::measured_hud_gpu_clock_hz(),
        // Independent actual CPU readings, complete online set only.
        // Use the same original bounded worker receipt and wake lifetime.
        cpu_clock_hz: super::hardware_info::measured_cpu_clock_hz(),
    };
    let mut cached = HOST_HUD_SENSORS.lock().unwrap_or_else(|error| error.into_inner());
    let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
    if stamp.can_publish(cached.as_ref().map(|last| last.stamp),
        Instant::now(), wake_epoch, HOST_HUD_SENSOR_MAX_AGE)
    {
        *cached = Some(HostHudSensorSample { stamp, readout });
    }
    drop(cached);

    // Same worker and lifetime as the existing sensors, but independently
    // stamped so a slow RAM observation cannot restamp or block sensor data.
    let stamp = HostReadStamp::begin();
    let mib = read_host_hud_ram();
    let mut ram = HOST_HUD_RAM.lock().unwrap_or_else(|error| error.into_inner());
    let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
    if stamp.can_publish(ram.as_ref().map(|last| last.stamp), Instant::now(), wake_epoch, HOST_HUD_SENSOR_MAX_AGE) {
        *ram = Some(HostHudRamSample { stamp, mib });
    }
}

// The HUD follows the original controls::NETWORK_OBSERVATION_VALID
// battery-ticket lifetime (15s, strict expiry), not the legacy 30s cache
// consumer. A read never restamps or extends the original observation.
const HUD_PACK_TICKET_AGE: Duration = Duration::from_secs(15);
/// Keep the accepted observation whole: the QAM must not combine an ETA
/// with direction or power from a different sampling ticket.
#[derive(Clone, Copy)]
struct BatteryReadback {
    stamp: HostReadStamp,
    battery: Battery,
}

pub(crate) struct QamBatteryReadback {
    /// Identity of the accepted worker observation; reading never renews it.
    pub(crate) ticket: (Instant, u64),
    pub(crate) percent: Option<u8>,
    pub(crate) direction: Option<bool>,
    pub(crate) full: bool,
    pub(crate) stopped: bool,
    pub(crate) low: bool,
    pub(crate) fault: bool,
    pub(crate) seconds: Option<u32>,
    pub(crate) power_mw: Option<u32>,
    pub(crate) ac_input_mw: Option<u32>,
    pub(crate) ac: Option<bool>,
    pub(crate) temp_tenths_c: Option<i16>,
    pub(crate) active_charge: Option<super::armada_power::ActiveChargeReadback>,
}

impl BatteryReadback {
    fn remaining_at(self, now: Instant, wake_epoch: u64) -> Option<Duration> {
        if self.stamp.wake_epoch != wake_epoch { return None; }
        let age = now.checked_duration_since(self.stamp.started)?;
        HUD_PACK_TICKET_AGE.checked_sub(age).filter(|d| !d.is_zero())
    }

    // The performance profile shows pack power independently of percentage,
    // but it must not outlive the exact same original battery observation.
    fn profile_pack_at(self, now: Instant, wake_epoch: u64) -> Option<PackReadout> {
        self.remaining_at(now, wake_epoch)?;
        Some(self.battery.pack_readout())
    }

    /// Pin every live HUD field to one immutable worker ticket and wake.
    /// The power projection does not require a percentage or a valid ETA.
    fn hud_at(self, now: Instant, wake_epoch: u64) -> Option<(HudBatteryValues, Duration)> {
        let (_, view, remaining) = self.ui_at(now, wake_epoch)?;
        let view = view?;
        let pack = PackReadout::new(view.power_mw, view.temp_tenths_c, view.direction, view.ac)
            .with_ac_input(view.ac_input_mw, view.full || view.stopped);
        // QAM and HUD share the explicit charging/discharging witness. Reject
        // sentinels before rounding; retain a nonzero sub-minute estimate.
        let eta_mins = view.seconds.and_then(|s| validate_eta_secs(u64::from(s)))
            .map(|s| ((s + 30) / 60).max(1));
        Some((HudBatteryValues {
            percent: view.percent.map(f32::from), pack, eta_mins,
            eta_charging: eta_mins.and(view.direction),
        }, remaining))
    }

    /// One accepted sample, including explicit absence or unknown. Keep the
    /// original expiry; the UI never borrows a second read or restamps it.
    fn ui_at(self, now: Instant, wake_epoch: u64) -> Option<(Battery, Option<QamBatteryReadback>, Duration)> {
        let remaining = self.remaining_at(now, wake_epoch)?;
        Some((self.battery, self.qam_at(now, wake_epoch), remaining))
    }

    fn qam_at(self, now: Instant, wake_epoch: u64) -> Option<QamBatteryReadback> {
        self.remaining_at(now, wake_epoch)?;
        let Battery::Present { percent, charge, details } = self.battery else {
            return None;
        };
        let direction = match charge {
            Charge::Charging if details.vpower_ac != Some(false) => Some(true),
            Charge::Discharging => Some(false),
            _ => None,
        };
        let power_mw = details.power_mw.and_then(watts_mw).filter(|_| !details.fault);
        let ac_input_mw = details.ac_input_mw.and_then(watts_mw)
            .filter(|&mw| mw >= 50 && details.vpower_ac != Some(false) && !details.fault);
        Some(QamBatteryReadback {
            ticket: (self.stamp.started, self.stamp.wake_epoch),
            percent,
            direction,
            full: charge == Charge::Full,
            stopped: charge == Charge::Stopped,
            low: details.low,
            fault: details.fault,
            seconds: details.seconds.filter(|_| direction.is_some() && !details.fault),
            power_mw,
            ac_input_mw,
            ac: details.vpower_ac.or_else(|| ac_input_mw.map(|_| true)),
            temp_tenths_c: details.tenths,
            active_charge: details.active_charge
                .filter(|(observed_wake, _)| *observed_wake == wake_epoch)
                .map(|(_, receipt)| receipt),
        })
    }
}

#[cfg(not(test))]
static PACK_CACHE: Mutex<Option<BatteryReadback>> = Mutex::new(None);

impl SystemStatus {
    /// Read-only copy from the same accepted worker ticket as QAM. Absence is
    /// not inferred from an expired, contended or missing cache.
    pub(crate) fn latest_ui_battery_readback() -> Option<(Battery, Option<QamBatteryReadback>, Duration)> {
        #[cfg(not(test))]
        {
            let sample = (*PACK_CACHE.try_lock().ok()?)?;
            sample.ui_at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch())
        }
        #[cfg(test)]
        { None }
    }

    /// Copy the original worker sample, never start a probe or consult the
    /// directionless legacy ETA helper. Its age and resume epoch cannot renew.
    pub(crate) fn latest_qam_battery_readback() -> Option<QamBatteryReadback> {
        #[cfg(not(test))]
        {
            let sample = (*PACK_CACHE.try_lock().ok()?)?;
            sample.qam_at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch())
        }
        #[cfg(test)]
        { None }
    }
}

#[cfg(not(test))]
impl SystemStatus {
    pub(crate) fn supplement_odin_pack_row(row: &str) -> std::borrow::Cow<'_, str> {
        supplement_pack_fields(row, read_pack_field)
    }

    /// Copy the same current worker ticket used by HUD/QAM, without any
    /// sensor I/O, cache renewal or replay after a resume.
    pub(crate) fn latest_pack_readout() -> Option<PackReadout> {
        let sample = (*PACK_CACHE.try_lock().ok()?)?;
        sample.profile_pack_at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch())
    }

    /// Passive HUD value and remaining original battery-ticket lifetime.
    /// The pack is independent of percentage; no worker, filesystem,
    /// device query, or cache mutation is performed here.
    pub(crate) fn latest_hud_pack_readout() -> Option<(HudBatteryValues, Duration)> {
        let sample = (*PACK_CACHE.try_lock().ok()?)?;
        sample.hud_at(Instant::now(), crate::odin_resume::recovery::global_wake_epoch())
    }
}

// Refuse partial/contradictory firmware snapshots instead of guessing power source.
#[cfg(any(test, target_os = "linux"))]
fn vpower_ac_state(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "online" | "on-line" | "on" | "ac" | "connected" | "1" => Some(true),
        "offline" | "off-line" | "off" | "battery" | "disconnected" | "0" => Some(false),
        _ => None,
    }
}

fn vpower_sample(mut get: impl FnMut(&str) -> Option<String>, fallback: Battery) -> Option<Battery> {
    let ac = vpower_ac_state(&get("ac_status")?)?;
    let raw_percent = get("battery_percent")?;
    let pct = raw_percent.trim();
    let percent = pct.strip_suffix('%').unwrap_or(pct).parse::<u8>().ok().filter(|n| *n <= 100)?;
    let charge = Charge::parse(get("battery_status")?.trim());
    if charge == Charge::Unknown || (charge == Charge::Charging && !ac) { return None; }
    let mut details = match fallback { Battery::Present { details, .. } => details, _ => Details::default() };
    let seconds = match charge {
        Charge::Charging => Some("secs_until_battery_full"),
        Charge::Discharging => Some("secs_until_shutdown_request"),
        _ => None,
    }.and_then(|key| validate_eta_secs(get(key)?.trim().parse().ok()?));
    // Files are published separately. Never combine a previous source/status
    // with subsequent capacity/ETA values across an unplug or charging step.
    let ac_after = vpower_ac_state(&get("ac_status")?)?;
    if ac != ac_after || Charge::parse(&get("battery_status")?) != charge { return None; }
    let same_charge = matches!(fallback, Battery::Present { charge: c, .. } if c == charge);
    if !same_charge { details.power_mw = None; }
    if !same_charge || !ac { details.ac_input_mw = None; }
    // A matching direction does not prove the separately selected sysfs pack
    // is this vpower pack. If vpower owns the observation, it owns its ETA.
    details.seconds = seconds;
    details.vpower_ac = Some(ac);
    Some(Battery::Present { percent: Some(percent), charge, details })
}

#[cfg(all(target_os = "linux", not(test)))]
fn read_vpower_value(key: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    // Fixed filenames, regular files only, no shell/FIFO blocking and no writes.
    if !matches!(key, "ac_status" | "battery_percent" | "battery_status"
        | "secs_until_battery_full" | "secs_until_shutdown_request") {
        return None;
    }
    let p = Path::new("/run/vpower").join(key);
    let f = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > 64 { return None; }
    let mut s = String::new();
    f.take(65).read_to_string(&mut s).ok()?;
    (s.len() <= 64).then_some(s)
}

// Automatic ROOT saver source is deliberately independent from the battery
// percentage/status tuple and from Settings' idle/sleep readback. A healthy
// firmware AC observation can stand alone; a missing/contradictory one cannot
// borrow a charge direction, percentage, sysfs fallback or older source.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const SAVER_ORIGIN_POLL: Duration = Duration::from_secs(5);
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const SAVER_ORIGIN_TTL: Duration = Duration::from_secs(15);
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const SAVER_ORIGIN_PROBE_BUDGET: Duration = Duration::from_secs(2);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SaverPowerVisit {
    owner: model::SteamId,
    login: u64,
    playing_revision: u64,
    visit: u64,
    wake_epoch: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SaverPowerTicket {
    visit: SaverPowerVisit,
    context_revision: u64,
    serial: u64,
    started: Instant,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SaverPowerReceipt {
    ticket: SaverPowerTicket,
    source: super::power::IdlePowerSource,
    // Changes only on a new/non-contiguous source; a normal same-source
    // refresh must not reset the minutes-long idle eligibility interval.
    generation: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SaverPowerReceipt {
    fn fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.ticket.started).is_some_and(|age| age < SAVER_ORIGIN_TTL)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Default)]
struct SaverPowerCache {
    visit: Option<SaverPowerVisit>,
    context_revision: u64,
    serial: u64,
    source_generation: u64,
    pending: Option<SaverPowerTicket>,
    last_attempt: Option<Instant>,
    accepted: Option<SaverPowerReceipt>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SaverPowerCache {
    fn enter(&mut self, visit: Option<SaverPowerVisit>) {
        if self.visit == visit { return; }
        // Keep the old actual worker owned until it drains; this generation
        // can no longer publish, even after an A -> B -> A visit round trip.
        self.context_revision = self.context_revision.saturating_add(1);
        self.visit = if self.context_revision == u64::MAX { None } else { visit };
        self.accepted = None;
        self.last_attempt = None;
    }

    fn begin(&mut self, visit: SaverPowerVisit, now: Instant)
        -> (Option<(super::power::IdlePowerSource, u64)>, Option<SaverPowerTicket>)
    {
        self.enter(Some(visit));
        if self.visit != Some(visit) { return (None, None); }
        if self.accepted.is_some_and(|r| !r.fresh(now)) { self.accepted = None; }
        let value = self.accepted.map(|r| (r.source, r.generation));
        let due = self.last_attempt.is_none_or(|at|
            now.checked_duration_since(at).is_none_or(|age| age >= SAVER_ORIGIN_POLL));
        if self.pending.is_some() || !due { return (value, None); }
        let Some(serial) = self.serial.checked_add(1) else {
            self.accepted = None;
            return (None, None);
        };
        self.serial = serial;
        let ticket = SaverPowerTicket { visit, context_revision: self.context_revision, serial, started: now };
        self.last_attempt = Some(now);
        self.pending = Some(ticket);
        (value, Some(ticket))
    }

    fn permits(&self, ticket: SaverPowerTicket, wake_epoch: u64) -> bool {
        self.pending == Some(ticket) && self.visit == Some(ticket.visit)
            && self.context_revision == ticket.context_revision
            && ticket.visit.wake_epoch == wake_epoch
    }

    fn finish(&mut self, ticket: SaverPowerTicket, now: Instant, wake_epoch: u64,
        source: Option<super::power::IdlePowerSource>)
    {
        if self.pending != Some(ticket) { return; }
        let current = self.permits(ticket, wake_epoch);
        self.pending = None;
        if !current {
            // On a wake without a new ROOT pass, the old accepted value
            // must also disappear immediately.
            if self.visit.is_some_and(|v| v.wake_epoch != wake_epoch) { self.enter(None); }
            return;
        }
        let timely = now.checked_duration_since(ticket.started)
            .is_some_and(|age| age < SAVER_ORIGIN_PROBE_BUDGET);
        let previous = self.accepted.take();
        let Some(source) = source.filter(|_| timely) else { return; };
        let generation = previous.filter(|r| r.source == source && r.fresh(now)
            && r.ticket.started < ticket.started && r.ticket.context_revision == ticket.context_revision)
            .map(|r| r.generation).or_else(|| self.source_generation.checked_add(1));
        let Some(generation) = generation else { return; };
        self.source_generation = generation;
        self.accepted = Some(SaverPowerReceipt { ticket, source, generation });
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn confirmed_saver_power_source(mut read: impl FnMut() -> Option<String>) -> Option<super::power::IdlePowerSource> {
    let first = super::power::parse_idle_power_source(&read()?)?;
    let second = super::power::parse_idle_power_source(&read()?)?;
    (first == second).then_some(first)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn saver_power_cache_id() -> egui::Id { egui::Id::unique("root-automatic-saver-power-origin") }

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl SystemStatus {
    /// Requested only from an eligible automatic ROOT draw; cached readback
    /// from the original bounded background ticket, never I/O on UI thread.
    pub(crate) fn saver_power_origin(ctx: &egui::Context, owner: model::SteamId,
        login: u64, playing_revision: u64, visit: u64, wake_epoch: u64)
        -> Option<(super::power::IdlePowerSource, u64)>
    {
        #[cfg(test)]
        { let _ = (ctx, owner, login, playing_revision, visit, wake_epoch); None }
        #[cfg(not(test))]
        {
            if crate::odin_resume::recovery::global_wake_epoch() != wake_epoch {
                Self::retire_saver_power_origin(ctx);
                return None;
            }
            let now = Instant::now();
            let visit = SaverPowerVisit { owner, login, playing_revision, visit, wake_epoch };
            let key = saver_power_cache_id();
            let (value, ticket) = ctx.data_mut(|d| {
                let mut st = d.get_temp::<SaverPowerCache>(key).unwrap_or_default();
                let out = st.begin(visit, now);
                d.insert_temp(key, st);
                out
            });
            // The preference timer may be minutes long, and initial AC may be
            // unknown. Retry only on a real eligible ROOT draw, never a spin.
            ctx.request_repaint_after(SAVER_ORIGIN_POLL);
            if let Some(ticket) = ticket {
                fn complete(ctx: &egui::Context, ticket: SaverPowerTicket, source: Option<super::power::IdlePowerSource>) {
                    let epoch = crate::odin_resume::recovery::global_wake_epoch();
                    ctx.data_mut(|d| {
                        if let Some(mut st) = d.get_temp::<SaverPowerCache>(saver_power_cache_id()) {
                            st.finish(ticket, Instant::now(), epoch, source);
                            d.insert_temp(saver_power_cache_id(), st);
                        }
                    });
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                let worker = ctx.clone();
                let spawned = std::thread::Builder::new().name("aurora-saver-power-origin".into()).spawn(move || {
                    let source = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| confirmed_saver_power_source(|| {
                        let epoch = crate::odin_resume::recovery::global_wake_epoch();
                        let allowed = worker.data(|d| d.get_temp::<SaverPowerCache>(saver_power_cache_id())
                            .is_some_and(|st| st.permits(ticket, epoch)))
                            && Instant::now().checked_duration_since(ticket.started)
                                .is_some_and(|age| age < SAVER_ORIGIN_PROBE_BUDGET);
                        // Existing allowlisted regular, non-followed, nonblocking
                        // AC firmware read. No battery, device-control or Settings I/O.
                        allowed.then(|| read_vpower_value("ac_status")).flatten()
                    }))).unwrap_or(None);
                    complete(&worker, ticket, source);
                });
                if spawned.is_err() { complete(ctx, ticket, None); }
            }
            if crate::odin_resume::recovery::global_wake_epoch() != wake_epoch {
                Self::retire_saver_power_origin(ctx);
                None
            } else { value }
        }
    }

    pub(crate) fn retire_saver_power_origin(ctx: &egui::Context) {
        ctx.data_mut(|d| {
            if let Some(mut st) = d.get_temp::<SaverPowerCache>(saver_power_cache_id()) {
                st.enter(None);
                d.insert_temp(saver_power_cache_id(), st);
            }
        });
    }
}

#[cfg(test)]
mod saver_power_origin_tests {
    use super::*;
    use super::super::power::IdlePowerSource::{Ac, Battery as OnBattery};

    fn visit() -> SaverPowerVisit {
        SaverPowerVisit { owner: 42, login: 3, playing_revision: 7, visit: 9, wake_epoch: 4 }
    }

    #[test]
    fn w52_saver_power_source_independent_of_bad_percent_charge_and_pack_absence() {
        let fallback = |charge| Battery::Present { percent: Some(100), charge, details: Details::default() };
        for (ac, charge, source) in [("offline", Charge::Stopped, OnBattery), ("online", Charge::Discharging, Ac)] {
            let invalid = |key: &str| match key {
                "ac_status" => Some(ac.to_owned()),
                "battery_percent" => Some("invalid".into()),
                _ => None,
            };
            // The old composite returns None, and the fallback would choose
            // the opposite AC policy. The new proof needs no valid pack.
            assert!(vpower_sample(invalid, fallback(charge)).is_none());
            assert_eq!(confirmed_saver_power_source(|| invalid("ac_status")), Some(source));
            assert!(vpower_sample(invalid, Battery::Absent).is_none());
            assert!(vpower_sample(invalid, Battery::Unknown).is_none());
        }
        let mut two = ["online", "offline"].into_iter();
        assert_eq!(confirmed_saver_power_source(|| two.next().map(str::to_owned)), None);
        let mut second_missing = [Some("online"), None].into_iter();
        assert_eq!(confirmed_saver_power_source(|| second_missing.next().flatten().map(str::to_owned)), None);
        for invalid in ["", "Full", "Stopped", "Discharging", "1\n0", "online\noffline"] {
            assert_eq!(confirmed_saver_power_source(|| Some(invalid.to_owned())), None);
        }
    }

    #[test]
    fn w52_saver_power_origin_refresh_switch_loss_and_expiry_are_exact() {
        let mut cache = SaverPowerCache::default();
        let t = Instant::now();
        let v = visit();
        let secs = |n| t + Duration::from_secs(n);
        let (value, first) = cache.begin(v, t);
        assert!(value.is_none());
        let first = first.unwrap();
        assert_eq!(cache.begin(v, t), (None, None), "single flight");
        cache.finish(first, t + Duration::from_millis(10), v.wake_epoch, Some(Ac));
        let (value, next) = cache.begin(v, secs(5));
        let ac = value.unwrap();
        assert_eq!(ac.0, Ac);
        let next = next.unwrap();
        cache.finish(next, secs(5) + Duration::from_millis(10), v.wake_epoch, Some(Ac));
        let (value, changed) = cache.begin(v, secs(10));
        assert_eq!(value, Some(ac), "same-source real refresh is contiguous");
        cache.finish(changed.unwrap(), secs(10) + Duration::from_millis(20), v.wake_epoch, Some(OnBattery));
        let (value, unknown) = cache.begin(v, secs(15));
        let battery = value.unwrap();
        assert_eq!(battery.0, OnBattery);
        assert_ne!(battery.1, ac.1);
        cache.finish(unknown.unwrap(), secs(15) + Duration::from_millis(10), v.wake_epoch, None);
        let (value, retry) = cache.begin(v, secs(16));
        assert_eq!((value, retry), (None, None), "no stale source or tight retry after failure");
        let (_, retry) = cache.begin(v, secs(20));
        cache.finish(retry.unwrap(), secs(20) + Duration::from_millis(10), v.wake_epoch, Some(Ac));
        let (value, spawn) = cache.begin(v, secs(21));
        let after_loss = value.unwrap();
        assert_eq!(after_loss.0, Ac);
        assert_ne!(after_loss.1, ac.1, "A-B-unknown-A requires a new idle window");
        assert!(spawn.is_none());
        let (value, expired) = cache.begin(v, secs(35)); // exactly original TTL
        assert!(value.is_none());
        cache.finish(expired.unwrap(), secs(35) + Duration::from_millis(10), v.wake_epoch, Some(Ac));
        let (value, _) = cache.begin(v, secs(36));
        assert_ne!(value.unwrap().1, after_loss.1, "no renewal over a proof gap");
    }

    #[test]
    fn w52_saver_power_origin_wake_old_ticket_timeout_rollback_and_visit_aba() {
        let mut cache = SaverPowerCache::default();
        let t = Instant::now();
        let v = visit();
        let (_, pending) = cache.begin(v, t);
        let pending = pending.unwrap();
        let other = SaverPowerVisit { playing_revision: v.playing_revision + 2, ..v };
        assert_eq!(cache.begin(other, t + Duration::from_secs(1)), (None, None));
        assert_eq!(cache.begin(v, t + Duration::from_secs(1)), (None, None));
        assert!(!cache.permits(pending, v.wake_epoch), "same visit ABA cannot revive old request");
        cache.finish(pending, t + Duration::from_secs(1), v.wake_epoch, Some(Ac));
        let (value, next) = cache.begin(v, t + Duration::from_secs(1));
        assert!(value.is_none());
        let next = next.unwrap();
        let wake = SaverPowerVisit { wake_epoch: v.wake_epoch + 1, ..v };
        assert_eq!(cache.begin(wake, t + Duration::from_secs(2)), (None, None));
        cache.finish(next, t + Duration::from_secs(2), wake.wake_epoch, Some(Ac));
        let (value, retry) = cache.begin(wake, t + Duration::from_secs(2));
        assert!(value.is_none());
        let retry = retry.unwrap();
        cache.finish(retry, t + Duration::from_secs(4), wake.wake_epoch, Some(OnBattery));
        assert_eq!(cache.begin(wake, t + Duration::from_secs(4)), (None, None), "deadline is not renewed at completion");
        let (_, fresh) = cache.begin(wake, t + Duration::from_secs(7));
        let fresh = fresh.unwrap();
        cache.finish(fresh, t + Duration::from_secs(7) + Duration::from_millis(10), wake.wake_epoch, Some(Ac));
        assert!(cache.begin(wake, t + Duration::from_secs(8)).0.is_some());
        let (value, new) = cache.begin(wake, t + Duration::from_secs(6));
        assert!(value.is_none(), "clock reversal retires the accepted proof");
        let new = new.unwrap();
        cache.finish(fresh, t + Duration::from_secs(8), wake.wake_epoch, Some(OnBattery));
        assert_eq!(cache.pending, Some(new), "old result cannot drain newer worker");
        cache.finish(new, t + Duration::from_secs(6) + Duration::from_millis(10), wake.wake_epoch, Some(Ac));
        assert!(cache.begin(wake, t + Duration::from_secs(7)).0.is_some());
        cache.enter(None);
        assert!(cache.accepted.is_none(), "leaving ROOT or explicit preview retires automatic proof");
    }
}

/// Some kernels expose the attributes even if their uevent is incomplete.
/// Only supplement the literal system battery; never stitch across a direction
/// change, an absent pack, or an unrelated peripheral.
fn supplement_pack_fields<'a>(
    row: &'a str, mut read: impl FnMut(&str) -> Option<String>,
) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let field = |key: &str| {
        let mut values = row.lines().filter_map(|l| l.strip_prefix("POWER_SUPPLY_")?.split_once('='))
            .filter_map(|(k, v)| (k == key).then_some(v.trim()));
        let first = values.next()?;
        Some(if values.all(|v| v == first) { first } else { "" })
    };
    if field("NAME") != Some("battery") || !field("TYPE").is_some_and(|v| v.eq_ignore_ascii_case("Battery"))
        || field("SCOPE").is_some_and(|v| v.eq_ignore_ascii_case("Device"))
        || !matches!(field("PRESENT"), None | Some("1")) {
        return Cow::Borrowed(row);
    }
    let Some(status) = field("STATUS").filter(|status| !status.is_empty()) else {
        return Cow::Borrowed(row);
    };
    let vi = (field("VOLTAGE_NOW"), field("CURRENT_NOW"));
    // Voltage and current may change without a STATUS change. When the
    // event lacks half the pair, replace it with both reads from this attempt
    // or leave the original incomplete. Do not repair contradictory fields.
    let refill_vi = matches!(field("POWER_NOW"), None | Some("0"))
        && (vi.0.is_none() || vi.1.is_none())
        && vi.0 != Some("") && vi.1 != Some("");
    let keys = [("power_now", "POWER_NOW"), ("temp", "TEMP")];
    if !refill_vi && !keys.iter().any(|(_, key)| field(key).is_none()) {
        return Cow::Borrowed(row);
    }
    let same_status = |raw: Option<String>| raw.is_some_and(|s| s.trim().eq_ignore_ascii_case(status));
    if !same_status(read("status")) { return Cow::Borrowed(row); }
    let mut read_number = |file| {
        let value = read(file)?;
        let value = value.trim();
        (value.len() <= 24 && value.parse::<i64>().is_ok()).then(|| value.to_owned())
    };
    let mut extra = String::new();
    for (file, key) in keys {
        if field(key).is_none() && let Some(value) = read_number(file) {
            extra.push_str(&format!("\nPOWER_SUPPLY_{key}={value}"));
        }
    }
    let pair = refill_vi.then(|| read_number("voltage_now").zip(read_number("current_now"))).flatten();
    if let Some((voltage, current)) = pair.as_ref() {
        extra.push_str(&format!("\nPOWER_SUPPLY_VOLTAGE_NOW={voltage}\nPOWER_SUPPLY_CURRENT_NOW={current}"));
    }
    if extra.is_empty() || !same_status(read("status")) {
        return Cow::Borrowed(row);
    }
    if pair.is_some() {
        let mut replacement = String::with_capacity(row.len() + extra.len());
        for line in row.lines().filter(|line| {
            !line.starts_with("POWER_SUPPLY_VOLTAGE_NOW=") && !line.starts_with("POWER_SUPPLY_CURRENT_NOW=")
        }) {
            replacement.push_str(line);
            replacement.push('\n');
        }
        replacement.push_str(extra.trim_start_matches('\n'));
        Cow::Owned(replacement)
    } else {
        Cow::Owned(format!("{row}{extra}"))
    }
}

#[cfg(not(test))]
fn read_pack_field(key: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    if !matches!(key, "status" | "power_now" | "voltage_now" | "current_now" | "temp") { return None; }
    let path = Path::new("/sys/class/power_supply/battery").join(key);
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let mut value = String::new();
    f.take(65).read_to_string(&mut value).ok()?;
    (value.len() <= 64).then_some(value)
}

/// Reconcile only this native worker observation. The pinned threshold probe
/// can contradict a positive charge indication, but its percentage is a
/// limit, not pack identity, current capacity, or the reason for a pause.
#[cfg(any(test, target_os = "linux"))]
fn sample_worker_pack(
    sysfs: Battery, vpower: impl FnMut(&str) -> Option<String>,
    active: impl FnOnce() -> Option<(u64, super::armada_power::ActiveChargeReadback)>,
) -> Battery {
    use super::hardware_info::BatteryStatus as Phase;
    let mut selected = vpower_sample(vpower, sysfs).unwrap_or(sysfs);
    let Battery::Present { charge, details, .. } = &mut selected else { return selected; };
    details.active_charge = None;
    let Some((wake, receipt)) = active() else { return selected; }; // No threshold proof: keep live phase.
    let ac_agrees = details.vpower_ac == Some(true) && receipt.ac == Some(true);
    if *charge == Charge::Charging
        && (receipt.ac == Some(false)
            || matches!(receipt.status, Phase::NotCharging | Phase::Full | Phase::Discharging)
            || (receipt.status == Phase::Unknown
                && !matches!(sysfs, Battery::Present { charge: Charge::Charging, .. })))
    {
        // Use the kernel pack's own fields for a positive stop: the ordinary
        // system observation and the repeated unique pinned pack agree. Do
        // not graft a different vpower pack's percentage or ETA onto it.
        if ac_agrees && receipt.status == Phase::NotCharging
            && let Battery::Present { percent, charge: Charge::Stopped, mut details } = sysfs
        {
            details.vpower_ac = Some(true);
            details.seconds = None;
            details.active_charge = Some((wake, receipt));
            return Battery::Present { percent, charge: Charge::Stopped, details };
        }
        *charge = Charge::Unknown;
        details.seconds = None;
        details.power_mw = None;
        if !ac_agrees {
            details.vpower_ac = None;
            details.ac_input_mw = None;
        }
    } else if receipt.status != Phase::Unknown {
        details.active_charge = Some((wake, receipt));
    }
    selected
}

pub(super) fn sample_battery<'a>(samples: impl IntoIterator<Item = Option<&'a str>>) -> Battery {
    #[cfg(not(test))]
    {
        // No cache publication here: the control worker validates the
        // original ticket after all bounded reads have completed.
        let rows = samples.into_iter().map(|s| s.map(SystemStatus::supplement_odin_pack_row)).collect::<Vec<_>>();
        let sysfs = sysfs_supplies(rows.iter().map(Option::as_deref));
        // Only this existing worker samples the native charge probe, on the same
        // wake. The read-only pack resolver also serves the offline replay tests.
        let battery = sample_worker_pack(sysfs, read_vpower_value, || {
            if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
                || crate::odin_sway::drm_probe::virtual_session()
            { return None; }
            let wake = crate::odin_resume::recovery::global_wake_epoch();
            let receipt = super::armada_power::probe_active_charge_readback(
                || read_vpower_value("ac_status").as_deref().and_then(vpower_ac_state))?;
            (wake == crate::odin_resume::recovery::global_wake_epoch()).then_some((wake, receipt))
        });
        update_host_load();
        battery
    }
    #[cfg(test)]
    { sysfs_supplies(samples) }
}

// The legacy fixture keeps using the same pure parser.
#[cfg(test)]
fn supplies<'a>(samples: impl IntoIterator<Item = Option<&'a str>>) -> Battery {
    sample_battery(samples)
}

fn accept_battery_readback(latest: &mut Option<BatteryReadback>, sample: BatteryReadback) {
    if latest.as_ref().is_none_or(|old| sample.stamp.started >= old.stamp.started) {
        *latest = Some(sample);
    }
}

pub(super) fn publish_battery_readback(started: Instant, battery: Battery) {
    #[cfg(not(test))]
    {
        let mut cache = PACK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
        accept_battery_readback(&mut cache, BatteryReadback {
            stamp: HostReadStamp { started, wake_epoch }, battery,
        });
    }
    #[cfg(test)]
    { let _ = (started, battery); }
}

pub(super) fn invalidate_battery_readback() {
    #[cfg(not(test))]
    { *PACK_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None; }
}

fn sysfs_supplies<'a>(samples: impl IntoIterator<Item = Option<&'a str>>) -> Battery {
    let mut fallback = Battery::Absent;
    let mut best = None;
    let mut ambiguous = false;
    let mut external = ExternalInput::default();
    let mut details = Details::default();
    for sample in samples {
        let Some(row) = sample else {
            fallback = Battery::Unknown;
            continue;
        };
        let get = |key: &str| {
            // The host prepends NAME. Identical duplicates are harmless,
            // conflicting values must not depend on field order.
            let mut values = row.lines().filter_map(|line| {
                let (k, v) = line.strip_prefix("POWER_SUPPLY_")?.split_once('=')?;
                (key == k).then_some(v.trim())
            });
            let first = values.next()?;
            Some(if values.all(|v| v == first) { first } else { "" })
        };
        let Some(kind) = get("TYPE") else {
            fallback = Battery::Unknown;
            continue;
        };
        if kind.is_empty() || kind.eq_ignore_ascii_case("unknown") || get("NAME") == Some("") {
            fallback = Battery::Unknown;
            continue;
        }
        if !kind.eq_ignore_ascii_case("battery") {
            external.observe(&get);
            continue;
        }
        let system = match get("SCOPE") {
            Some(v) if v.eq_ignore_ascii_case("Device") => continue,
            Some(v) if v.eq_ignore_ascii_case("System") => true,
            Some("Unknown") | None => false,
            _ => {
                fallback = Battery::Unknown;
                continue;
            }
        };
        match get("PRESENT") {
            Some("0") => continue,
            Some("1") | None => {}
            _ => {
                fallback = Battery::Unknown;
                continue;
            }
        }
        if !system {
            let name = get("NAME").unwrap_or_default().to_ascii_lowercase();
            let conventional = matches!(
                name.as_str(),
                "battery" | "bms" | "main-battery" | "qcom-battery" | "qcom-battmgr-bat"
            ) || name.strip_prefix("bat").is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
            if !conventional {
                fallback = Battery::Unknown;
                continue;
            }
        }
        let level = percent(&get);
        let charge = Charge::parse(get("STATUS").unwrap_or_default());
        let value = (level, charge);
        let primary = get("NAME").is_some_and(|n| n.eq_ignore_ascii_case("battery") || n.eq_ignore_ascii_case("BAT0"));
        // A peripheral with a readable level must not replace an explicit
        // system battery just because its fuel gauge is still starting up.
        let rank = (system, level.is_some(), primary, charge != Charge::Unknown);
        match best {
            Some((old, prev)) if old == rank => {
                ambiguous |= prev != value;
                details.common(Details::read(&get, charge, level));
            }
            Some((old, _)) if old > rank => {}
            _ => {
                best = Some((rank, value));
                details = Details::read(&get, charge, level);
                ambiguous = false;
            }
        }
    }
    if ambiguous {
        return Battery::Unknown;
    }
    details.ac_input_mw = external.mw();
    best.map_or(fallback, |(_, (percent, charge))| Battery::Present { percent, charge, details })
}

/// One retry after a missing reading. Then wait for normal cache expiry or
/// an explicit refresh, without creating an idle polling loop.
#[derive(Default)]
pub(super) struct Refresh {
    pub last: Option<Instant>,
    retry: bool,
    retried: bool,
    settling: bool,
}

impl Refresh {
    pub fn after_gap() -> Self {
        Self { settling: true, ..Self::default() }
    }

    pub fn finish(&mut self, now: Instant, incomplete: bool) {
        // On wake a still-unavailable radio or an empty supply list can
        // look conclusive. Recheck once, even if that first read succeeded.
        if self.settling {
            if self.last.is_none() {
                self.last = Some(now);
                self.retry = true;
                self.retried = true;
                return;
            }
            // An early manual read must not postpone the existing deadline.
            if !self.due(now) {
                return;
            }
            self.settling = false;
        }
        self.last = Some(now);
        self.retry = incomplete && !self.retried;
        self.retried = incomplete;
    }
    pub fn due(&self, now: Instant) -> bool {
        self.last.is_none_or(|last| {
            now.saturating_duration_since(last) >= Duration::from_secs(if self.retry { 3 } else { 15 })
        })
    }
    pub fn retry_after(&self, now: Instant) -> Option<Duration> {
        if !self.retry {
            return None;
        }
        let left = Duration::from_secs(3).checked_sub(now.saturating_duration_since(self.last?))?;
        (!left.is_zero()).then_some(left)
    }
}

pub(super) fn minute() -> Option<(u64, u64)> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(minute_at(secs))
}

fn minute_at(secs: u64) -> (u64, u64) {
    (secs / 60, 60 - secs % 60)
}

fn validate_eta_secs(secs: u64) -> Option<u32> {
    if secs == 0
        || secs == 65_535
        || secs == u64::from(u32::MAX)
        || secs > u64::from(CHARGING_ETA_MAX_SECS)
    {
        return None;
    }
    u32::try_from(secs).ok()
}

fn validate_eta_mins(mins: u64) -> Option<u32> {
    if mins == 0
        || mins == 65_535
        || mins == u64::from(u32::MAX)
        || mins > u64::from(CHARGING_ETA_MAX_MINS)
    {
        return None;
    }
    validate_eta_secs(mins.saturating_mul(60))
}

/// Pure parser for `/usr/libexec/armada/armada-steam-charging-eta` stdout.
///
/// Accepts plain integer minutes (`"45"`), suffixed forms (`"45m"`, `"45 min"`,
/// `"1h 30m"`, `"2h"`, `"1:30"`), and simple `key=value` / JSON payloads
/// (`minutes=45`, `eta_secs=2700`, `{"minutes": 45}`), returning seconds.
/// Rejects empty, malformed, negative, zero, oversized, and 16/32-bit
/// wraparound sentinel values (`65535`, `4294967295`).
pub(crate) fn parse_charging_eta_output(raw: &str) -> Option<u32> {
    if raw.len() > CHARGING_ETA_MAX_BYTES as usize {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t') {
        return None;
    }
    let first_line = trimmed.lines().next()?.trim();
    if first_line.is_empty() {
        return None;
    }
    let lower = first_line.to_ascii_lowercase();
    if matches!(lower.as_str(), "n/a" | "na" | "none" | "unknown" | "--" | "-" | "unavailable" | "full") {
        return None;
    }

    // JSON object payload (e.g. {"minutes":45} or {"eta_secs":2700})
    if first_line.starts_with('{') && first_line.ends_with('}') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(first_line) {
            for key in ["eta_secs", "seconds", "remaining_secs"] {
                if let Some(secs) = val.get(key).and_then(|v| v.as_u64()) {
                    return validate_eta_secs(secs);
                }
            }
            for key in ["eta_minutes", "minutes", "eta_mins", "mins"] {
                if let Some(mins) = val.get(key).and_then(|v| v.as_u64()) {
                    return validate_eta_mins(mins);
                }
            }
            return None;
        }
        return None;
    }

    // key=value payload (e.g. "minutes=45" or "eta_secs=2700")
    if let Some((k, v)) = lower.split_once('=') {
        let k = k.trim();
        let v = v.trim();
        let num = v.parse::<u64>().ok()?;
        return match k {
            "s" | "sec" | "secs" | "seconds" | "eta_secs" | "remaining_secs" => validate_eta_secs(num),
            "m" | "min" | "mins" | "minutes" | "eta_minutes" | "eta_mins" => validate_eta_mins(num),
            _ => None,
        };
    }

    // Plain integer minutes (e.g. "45")
    if let Ok(mins) = lower.parse::<u64>() {
        return validate_eta_mins(mins);
    }

    // H:MM format (e.g. "1:30")
    if let Some((h_str, m_str)) = lower.split_once(':') {
        if !m_str.contains(':') && m_str.len() == 2 {
            let h = h_str.trim().parse::<u64>().ok()?;
            let m = m_str.trim().parse::<u64>().ok()?;
            if m < 60 {
                return validate_eta_mins(h.saturating_mul(60).saturating_add(m));
            }
        }
        return None;
    }

    // Suffixed human-readable forms: "1h 30m", "1h30m", "2h", "45m", "45 min", "90s"
    let compact: String = lower.split_whitespace().collect();
    if let Some(secs_str) = compact
        .strip_suffix("seconds")
        .or_else(|| compact.strip_suffix("secs"))
        .or_else(|| compact.strip_suffix("sec"))
        .or_else(|| compact.strip_suffix('s'))
        && let Ok(secs) = secs_str.parse::<u64>()
    {
        return validate_eta_secs(secs);
    }
    if let Some((h_part, rest)) = compact.split_once('h') {
        let h = h_part.parse::<u64>().ok()?;
        let rest = rest.trim_start_matches("rs").trim_start_matches('r');
        let m = if rest.is_empty() {
            0
        } else {
            let m_str = rest
                .strip_suffix("minutes")
                .or_else(|| rest.strip_suffix("mins"))
                .or_else(|| rest.strip_suffix("min"))
                .or_else(|| rest.strip_suffix('m'))?;
            m_str.parse::<u64>().ok()?
        };
        if m < 60 {
            return validate_eta_mins(h.saturating_mul(60).saturating_add(m));
        }
        return None;
    }
    if let Some(m_str) = compact
        .strip_suffix("minutes")
        .or_else(|| compact.strip_suffix("mins"))
        .or_else(|| compact.strip_suffix("min"))
        .or_else(|| compact.strip_suffix('m'))
        && let Ok(mins) = m_str.parse::<u64>()
    {
        return validate_eta_mins(mins);
    }

    None
}

#[derive(Default)]
struct ChargingEtaCache {
    epoch: u64,
    last_probe: Option<Instant>,
    last_input: Option<Instant>,
    in_flight: bool,
    eta_secs: Option<u32>,
}

impl ChargingEtaCache {
    fn enter_epoch(&mut self, epoch: u64) {
        if self.epoch != epoch {
            // Retain the single-worker guard; a late pre-sleep sample cannot publish.
            self.epoch = epoch;
            self.eta_secs = None;
            self.last_probe = None;
            self.last_input = None;
        }
    }

    fn finish(&mut self, ticket: u64, now: Instant, value: Option<u32>) -> bool {
        self.in_flight = false;
        if self.epoch != ticket {
            return false;
        }
        self.last_probe = Some(now);
        std::mem::replace(&mut self.eta_secs, value) != value
    }

    // Called only while rendering. No idle timer and no UI-thread filesystem probes.
    fn claim_probe(&mut self, now: Instant, input: bool) -> bool {
        if input { self.last_input = Some(now); }
        let interactive = self.last_input.and_then(|t| now.checked_duration_since(t))
            .is_some_and(|age| age < Duration::from_secs(30));
        let ttl = if interactive && self.eta_secs.is_some() {
            CHARGING_ETA_CACHE_TTL
        } else {
            Duration::from_secs(60)
        };
        if self.in_flight || self.last_probe.and_then(|t| now.checked_duration_since(t))
            .is_some_and(|age| age < ttl) { return false; }
        self.in_flight = true;
        true
    }
}

static CHARGING_ETA_CACHE: OnceLock<Mutex<ChargingEtaCache>> = OnceLock::new();

fn run_charging_eta_helper_blocking() -> Option<u32> {
    let bin = Path::new(ARMADA_CHARGING_ETA_BIN);
    if !bin.is_file() {
        return None;
    }
    let mut child = Command::new(bin)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + CHARGING_ETA_TIMEOUT;
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(CHARGING_ETA_POLL_STEP);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !exited_ok {
        return None;
    }
    let mut buf = Vec::with_capacity(128);
    child
        .stdout
        .take()?
        .take(CHARGING_ETA_MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > CHARGING_ETA_MAX_BYTES {
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    parse_charging_eta_output(&text)
}

/// Asynchronous off-thread reader for `/usr/libexec/armada/armada-steam-charging-eta`.
/// Returns the last cached reading immediately without ever blocking the UI thread,
/// spawning at most one bounded-timeout background probe per TTL window.
pub(crate) fn read_armada_charging_eta_async(ctx: Option<&egui::Context>) -> Option<u32> {
    let lock = CHARGING_ETA_CACHE.get_or_init(|| Mutex::new(ChargingEtaCache::default()));
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    let epoch = crate::odin_resume::recovery::global_wake_epoch();
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    let epoch = 0;
    let input = ctx.is_some_and(|c| c.input(|i| !i.raw.events.is_empty()));
    let (cached, should_spawn) = {
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.enter_epoch(epoch);
        let spawn = st.claim_probe(Instant::now(), input);
        (st.eta_secs, spawn)
    };
    if should_spawn {
        let wake_ctx = ctx.cloned();
        let spawned = std::thread::Builder::new()
            .name("armada-charging-eta".into())
            .spawn(move || {
                let result = run_charging_eta_helper_blocking();
                let changed = lock.lock().unwrap_or_else(|e| e.into_inner())
                    .finish(epoch, Instant::now(), result);
                if changed && let Some(c) = wake_ctx {
                    crate::perf_trace::wake(crate::perf_trace::Wake::Eta);
                    c.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        if spawned.is_err() {
            let changed = lock.lock().unwrap_or_else(|e| e.into_inner())
                .finish(epoch, Instant::now(), None);
            if changed && let Some(c) = ctx {
                crate::perf_trace::wake(crate::perf_trace::Wake::Eta);
                c.request_repaint_of(egui::ViewportId::ROOT);
            }
        }
    }
    cached
}

#[cfg(test)]
mod pack_power_tests {
    #[test]
    fn m55e_performance_draw_does_not_outlive_the_original_pack_ticket() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp, HUD_PACK_TICKET_AGE};
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let sample = |started, wake_epoch, battery| BatteryReadback {
            stamp: HostReadStamp { started, wake_epoch },
            battery,
        };
        let discharge = |power_mw| Battery::Present {
            percent: None,
            charge: Charge::Discharging,
            details: Details { power_mw, vpower_ac: Some(false), ..Details::default() },
        };
        let old = sample(start, 7, discharge(Some(7_400)));
        let power = |receipt: BatteryReadback, now, wake| receipt.profile_pack_at(now, wake)
            .and_then(|p| p.system_power_watts);
        let edge = start + HUD_PACK_TICKET_AGE;
        assert_eq!(power(old, edge - Duration::from_millis(1), 7), Some(7.4));
        assert_eq!(power(old, edge, 7), None);
        assert_eq!(power(old, start, 8), None, "resume need not advance the monotonic clock");
        let future = sample(start + Duration::from_millis(1), 7, discharge(Some(7_400)));
        assert_eq!(power(future, start, 7), None);

        let next = start + Duration::from_secs(1);
        assert_eq!(power(sample(next, 8, discharge(None)), next, 8), None);
        assert_eq!(power(sample(next, 8, Battery::Unknown), next, 8), None);
        assert_eq!(power(sample(next, 8, discharge(Some(0))), next, 8), Some(0.0));
        assert_eq!(power(sample(next, 8, discharge(Some(8_650))), next, 8), Some(8.65));
    }

    #[test]
    fn w52_hud_pack_ticket_expires_without_renewal_or_requiring_a_percentage() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let battery = super::Battery::Present {
            percent: None,
            charge: super::Charge::Discharging,
            details: super::Details { power_mw: Some(12_000), tenths: Some(315),
                vpower_ac: Some(false), ..Default::default() },
        };
        let pack = battery.pack_readout();
        assert_eq!(pack.system_power_watts, Some(12.0));
        assert_eq!(pack.temp_tenths_c, Some(315));
        let original = super::BatteryReadback {
            stamp: super::HostReadStamp { started: start, wake_epoch: 7 }, battery,
        };
        let projected = |ticket: super::BatteryReadback, now| {
            ticket.hud_at(now, 7).map(|(view, remaining)| (view.pack, remaining))
        };
        assert_eq!(projected(original, start), Some((pack, Duration::from_secs(15))));
        assert_eq!(projected(original, start + Duration::from_secs(14)), Some((pack, Duration::from_secs(1))));
        let before = start + Duration::from_secs(15) - Duration::from_nanos(1);
        assert_eq!(projected(original, before), Some((pack, Duration::from_nanos(1))));
        for age in [15, 16, 30, 31] {
            assert_eq!(projected(original, start + Duration::from_secs(age)), None);
        }
        assert_eq!(projected(original, start - Duration::from_secs(1)), None);
        assert!(super::BatteryReadback { battery: super::Battery::Unknown, ..original }.hud_at(before, 7).is_none());
        // Only a genuinely newer observation can re-arm this lifetime.
        let next = start + Duration::from_secs(16);
        let renewed = super::BatteryReadback { stamp: super::HostReadStamp { started: next, wake_epoch: 7 }, ..original };
        assert_eq!(projected(renewed, next), Some((pack, Duration::from_secs(15))));
    }

    #[test]
    fn hud_pack_old_wake_and_directional_eta_share_ticket() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let make = |charge, ac, seconds, fault| BatteryReadback {
            stamp: HostReadStamp { started: now, wake_epoch: 4 },
            battery: Battery::Present { percent: None, charge, details: Details {
                vpower_ac: ac, seconds, fault, power_mw: Some(12_000),
                tenths: Some(315), ..Default::default()
            } },
        };
        for (state, ac, secs, direction, minutes) in [
            (Charge::Discharging, false, 2280, false, 38),
            (Charge::Charging, true, 1140, true, 19),
        ] {
            let ticket = make(state, Some(ac), Some(secs), false);
            let (view, remaining) = ticket.hud_at(now, 4).unwrap();
            assert_eq!((view.eta_charging, view.eta_mins), (Some(direction), Some(minutes)));
            assert_eq!(view.pack.charging, Some(direction));
            assert_eq!(view.pack.system_power_watts, (!direction).then_some(12.0));
            assert_eq!(view.pack.temp_tenths_c, Some(315));
            assert_eq!(remaining, Duration::from_secs(15));
            assert!(ticket.hud_at(now, 5).is_none());
            assert!(ticket.hud_at(now + remaining, 4).is_none());
        }
        for ticket in [
            make(Charge::Full, Some(true), Some(2280), false),
            make(Charge::Stopped, Some(true), Some(2280), false),
            make(Charge::Unknown, None, Some(2280), false),
            make(Charge::Charging, Some(false), Some(1140), false),
            make(Charge::Discharging, Some(false), Some(2280), true),
            make(Charge::Discharging, Some(false), None, false),
            make(Charge::Discharging, Some(false), Some(u32::MAX), false),
        ] {
            let (view, _) = ticket.hud_at(now, 4).unwrap();
            assert_eq!((view.eta_mins, view.eta_charging), (None, None));
            assert_eq!(view.pack.temp_tenths_c, Some(315));
        }
        for battery in [Battery::Absent, Battery::Unknown] {
            assert!(BatteryReadback { stamp: HostReadStamp { started: now, wake_epoch: 4 }, battery }
                .hud_at(now, 4).is_none());
        }
    }

    #[test]
    fn w52_m24r_active_charge_is_retired_on_wake_or_expiry() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp};
        use super::super::{armada_power::ActiveChargeReadback, hardware_info::BatteryStatus};
        let now = std::time::Instant::now();
        let receipt = ActiveChargeReadback { threshold_pct: 80, status: BatteryStatus::NotCharging, ac: Some(true) };
        let sample = |published_wake, observed_wake| BatteryReadback {
            stamp: HostReadStamp { started: now, wake_epoch: published_wake },
            battery: Battery::Present { percent: Some(80), charge: Charge::Stopped,
                details: Details { active_charge: Some((observed_wake, receipt)), ..Default::default() } },
        };
        assert_eq!(sample(2,2).qam_at(now,2).unwrap().active_charge, Some(receipt));
        assert!(sample(2,2).qam_at(now,3).is_none());
        assert_eq!(sample(3,2).qam_at(now,3).unwrap().active_charge, None);
        assert!(sample(2,2).qam_at(now + std::time::Duration::from_secs(15), 2).is_none());
    }

    #[test]
    fn w52_m26a_internal_battery_ui_snapshot_rejects_mixed_pack_phase_and_stale_ticket() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp, sysfs_supplies};
        use super::super::{armada_power::ActiveChargeReadback, hardware_info::BatteryStatus as Phase,
            power::{BatteryUiSnapshot, HeaderBatteryKind as Kind}};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let stamp = HostReadStamp { started: now, wake_epoch: 3 };
        let internal = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_CAPACITY=18\nPOWER_SUPPLY_STATUS=Discharging";
        let peripheral = "POWER_SUPPLY_NAME=controller\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=Device\nPOWER_SUPPLY_CAPACITY=99\nPOWER_SUPPLY_STATUS=Charging";
        let absent = |battery| BatteryReadback { stamp, battery };
        let project = |readback: BatteryReadback| {
            let (battery, pack, remaining) = readback.ui_at(now, 3).unwrap();
            assert_eq!(remaining, Duration::from_secs(15));
            BatteryUiSnapshot::from_worker(battery, pack)
        };
        for rows in [[Some(internal), Some(peripheral)], [Some(peripheral), Some(internal)]] {
            let v = project(absent(sysfs_supplies(rows)));
            assert_eq!((v.display.percent, v.display.kind, v.phase), (Some(18), Kind::Low, Phase::Discharging));
            assert!(v.display.low_level() && v.detail.contains("18%"));
            assert!(!v.detail.contains("99%"));
        }
        let charging = |charge, ac, receipt, percent| absent(Battery::Present {
            percent, charge, details: Details { vpower_ac: ac, active_charge: receipt,
                ..Default::default() },
        });
        // Same percent does not make independent phase or threshold receipts identical.
        let wrong = Some((3, ActiveChargeReadback { threshold_pct: 80, status: Phase::Charging, ac: Some(true) }));
        let drained = project(charging(Charge::Discharging, Some(false), wrong, Some(18)));
        assert_eq!((drained.display.kind, drained.phase, drained.display.charge_limit), (Kind::Low, Phase::Discharging, None));
        assert!(!drained.display.green());
        let charged = project(charging(Charge::Charging, Some(true), wrong, Some(18)));
        assert_eq!((charged.display.kind, charged.phase, charged.display.charge_limit), (Kind::Charging, Phase::Charging, Some(80)));
        assert!(charged.display.green() && !charged.display.low_level());
        let ambiguous = project(charging(Charge::Charging, Some(false), wrong, Some(18)));
        assert_eq!((ambiguous.phase, ambiguous.display.charge_limit), (Phase::Unknown, None));
        assert!(!ambiguous.display.green());
        let no_ac = project(charging(Charge::Charging, None, None, Some(18)));
        assert_eq!((no_ac.display.kind, no_ac.phase), (Kind::Charging, Phase::Charging));
        assert!(!no_ac.display.green());
        let no_level = project(charging(Charge::Stopped, Some(true), None, None));
        assert_eq!((no_level.display.percent, no_level.display.kind), (None, Kind::Stopped));
        assert_eq!(project(absent(Battery::Absent)).display.kind, Kind::Absent);
        assert_eq!(project(absent(Battery::Unknown)).display.kind, Kind::Unknown);
        for value in [Battery::Absent, Battery::Unknown, sysfs_supplies([Some(internal)])] {
            assert!(absent(value).ui_at(now, 4).is_none());
            assert!(absent(value).ui_at(now + Duration::from_secs(15), 3).is_none());
            assert!(absent(value).ui_at(now - Duration::from_nanos(1), 3).is_none());
        }
    }

    // Offline, through the worker's real parser, arbitration and public projections;
    // no power-supply files, helper process or settings mutation.
    fn m35w_pack_replay(
        kernel_status: &str, kernel_percent: u8, firmware_status: Option<&str>,
        receipt: Option<(super::super::hardware_info::BatteryStatus, Option<bool>)>,
        at: std::time::Instant,
    ) -> super::BatteryReadback {
        use super::super::armada_power::ActiveChargeReadback;
        let row = format!("POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_STATUS={kernel_status}\nPOWER_SUPPLY_CAPACITY={kernel_percent}");
        let sysfs = super::sysfs_supplies([Some(row.as_str())]);
        let mut phase_reads = 0;
        let battery = super::sample_worker_pack(sysfs, |key| match key {
            "ac_status" => Some("online".into()),
            "battery_status" => { phase_reads += 1; firmware_status.map(str::to_owned) }
            "battery_percent" => Some("80%".into()),
            "secs_until_battery_full" => Some("1200".into()),
            _ => None,
        }, || receipt.map(|(status, ac)| (7, ActiveChargeReadback { threshold_pct: 80, status, ac })));
        assert_eq!(phase_reads, if firmware_status.is_some() { 2 } else { 1 });
        super::BatteryReadback { stamp: super::HostReadStamp { started: at, wake_epoch: 7 }, battery }
    }

    #[test]
    fn w53_m35w_charge_cap_same_percent_stop_failure_and_recovery() {
        use super::super::{hardware_info::BatteryStatus as Phase, power::BatteryUiSnapshot};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let ac = Some(true);
        let charge = Some("Charging");
        let mut cache = None;
        let rows = [
            ("Charging", charge, Some((Phase::Charging, ac)), Phase::Charging, Some(80)),
            ("Not charging", charge, Some((Phase::NotCharging, ac)), Phase::NotCharging, Some(80)),
            // A stable limit with no usable kernel phase does not certify the
            // repeatedly stale firmware claim; do not infer pause or protection.
            ("Unknown", charge, Some((Phase::Unknown, ac)), Phase::Unknown, None),
            ("Unknown", None, None, Phase::Unknown, None),
            // A fresh, independently supported phase needs no threshold ABI.
            ("Charging", charge, None, Phase::Charging, None),
            ("Charging", charge, Some((Phase::Charging, ac)), Phase::Charging, Some(80)),
        ];
        for (i, (sys, fw, proof, expected, limit)) in rows.into_iter().enumerate() {
            let at = start + Duration::from_secs(i as u64);
            let ticket = m35w_pack_replay(sys, 80, fw, proof, at);
            super::accept_battery_readback(&mut cache, ticket);
            if i != 0 {
                let late = m35w_pack_replay("Charging", 80, charge, Some((Phase::Charging, ac)), start);
                super::accept_battery_readback(&mut cache, late);
            }
            let accepted = cache.unwrap();
            let (raw, qam, _) = accepted.ui_at(at, 7).unwrap();
            let qam = qam.unwrap();
            let (hud, _) = accepted.hud_at(at, 7).unwrap();
            let positive = expected == Phase::Charging;
            assert_eq!((qam.ticket, qam.percent), ((at, 7), Some(80)));
            assert_eq!((qam.direction, qam.seconds), (positive.then_some(true), positive.then_some(1200)));
            assert_eq!(qam.stopped, expected == Phase::NotCharging);
            assert_eq!((hud.eta_charging, hud.eta_mins), (positive.then_some(true), positive.then_some(20)));
            let ui = BatteryUiSnapshot::from_worker(raw, Some(qam));
            assert_eq!((ui.phase, ui.display.green(), ui.display.charge_limit), (expected, positive, limit));
            assert_eq!(raw.is_plugged_charging(), positive);
            assert!(accepted.ui_at(at, 8).is_none());
        }
    }

    #[test]
    fn w53_m35w_charge_cap_conflicting_sources_never_certify_pause_or_mix_packs() {
        use super::super::{hardware_info::BatteryStatus as Phase, power::BatteryUiSnapshot};
        let now = std::time::Instant::now();
        for (kernel, phase, ac) in [
            ("Charging", Phase::NotCharging, Some(true)),
            ("Not charging", Phase::NotCharging, None),
            ("Not charging", Phase::NotCharging, Some(false)),
            ("Discharging", Phase::Discharging, Some(true)),
            ("Full", Phase::Full, Some(true)),
        ] {
            let sample = m35w_pack_replay(kernel, 80, Some("Charging"), Some((phase, ac)), now);
            let (raw, qam, _) = sample.ui_at(now, 7).unwrap();
            let qam = qam.unwrap();
            assert_eq!((qam.stopped, qam.direction, qam.seconds, qam.active_charge), (false, None, None, None));
            let ui = BatteryUiSnapshot::from_worker(raw, Some(qam));
            assert_eq!((ui.phase, ui.display.green(), ui.display.charge_limit), (Phase::Unknown, false, None));
        }
        // If the pinned kernel pack wins, use that pack's actual percentage,
        // not the firmware's 80% or the independently observed threshold of 80.
        let separate = m35w_pack_replay("Not charging", 76, Some("Charging"),
            Some((Phase::NotCharging, Some(true))), now);
        let qam = separate.qam_at(now, 7).unwrap();
        assert_eq!((qam.percent, qam.stopped, qam.seconds), (Some(76), true, None));
    }

    #[test]
    fn w52_qam_battery_keeps_one_original_direction_ticket() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let stamp = HostReadStamp { started: now, wake_epoch: 2 };
        let before = now + Duration::from_secs(15) - Duration::from_nanos(1);
        let expired = now + Duration::from_secs(15);
        let make = |charge, ac, seconds, fault| BatteryReadback {
            stamp,
            battery: Battery::Present {
                percent: None,
                charge,
                details: Details {
                    seconds: Some(seconds), vpower_ac: ac, fault,
                    power_mw: Some(1400), ac_input_mw: Some(4800),
                    low: charge == Charge::Discharging, ..Default::default()
                },
            },
        };
        let charging = make(Charge::Charging, Some(true), 2420, false);
        assert!(charging.qam_at(now - Duration::from_nanos(1), 2).is_none());
        assert!(charging.qam_at(now, 3).is_none(), "other wake generation");
        let readback = charging.qam_at(before, 2).expect("current ticket");
        assert_eq!(readback.ticket, (now,2));
        assert_eq!(charging.qam_at(now,2).unwrap().ticket, readback.ticket, "reading does not refresh identity");
        let replacement=BatteryReadback{ stamp:HostReadStamp{started:before,wake_epoch:2}, ..charging };
        assert_ne!(replacement.qam_at(before,2).unwrap().ticket,readback.ticket);
        assert_eq!(readback.direction, Some(true));
        assert_eq!(readback.seconds, Some(2420));
        assert!(charging.qam_at(expired, 2).is_none(), "reading does not renew a ticket");

        let draining = make(Charge::Discharging, Some(false), 1190, false)
            .qam_at(now, 2).unwrap();
        assert_eq!((draining.direction, draining.seconds), (Some(false), Some(1190)));
        assert!(draining.low);
        assert_eq!((draining.ac, draining.ac_input_mw), (Some(false), None));
        let invalid = make(Charge::Charging, Some(false), 123, false).qam_at(now, 2).unwrap();
        assert_eq!((invalid.direction, invalid.seconds), (None, None));
        let unknown = make(Charge::Unknown, None, 3600, false).qam_at(now, 2).unwrap();
        assert_eq!((unknown.direction, unknown.seconds), (None, None));
        let full = make(Charge::Full, Some(true), 3600, false).qam_at(now, 2).unwrap();
        assert!(full.full && full.direction.is_none() && full.seconds.is_none());
        let fault = make(Charge::Discharging, None, 3600, true).qam_at(now, 2).unwrap();
        assert!(fault.fault && fault.seconds.is_none() && fault.ac_input_mw.is_none());
        let stopped = make(Charge::Stopped, Some(true), 900, false).qam_at(now, 2).unwrap();
        assert!(stopped.stopped && stopped.direction.is_none() && stopped.seconds.is_none());
        let next = BatteryReadback { stamp: HostReadStamp { started: expired, wake_epoch: 2 },
            ..make(Charge::Charging, Some(true), 1140, false) };
        let mut latest = None;
        super::accept_battery_readback(&mut latest, next);
        super::accept_battery_readback(&mut latest, make(Charge::Discharging, Some(false), 1190, false));
        let current = latest.unwrap().qam_at(expired, 2).expect("late older pack cannot replace current");
        assert_eq!((current.direction, current.seconds), (Some(true), Some(1140)));
        assert!(latest.unwrap().qam_at(expired + Duration::from_secs(15), 2).is_none());
        assert!(BatteryReadback { stamp, battery: Battery::Unknown }.qam_at(now, 2).is_none());
    }

    #[test]
    fn m29j_vpower_does_not_use_another_packs_eta_even_in_the_same_direction() {
        use super::{Battery, BatteryReadback, Charge, Details, HostReadStamp, vpower_sample};
        let other = Battery::Present { percent: Some(40), charge: Charge::Charging,
            details: Details { seconds: Some(780), ..Default::default() } };
        let now = std::time::Instant::now();
        let project = |eta: Option<&str>| {
            let pack = vpower_sample(|name| match name {
                "ac_status" => Some("1".to_owned()),
                "battery_status" => Some("Charging".to_owned()),
                "battery_percent" => Some("56".to_owned()),
                "secs_until_battery_full" => eta.map(str::to_owned),
                _ => None,
            }, other).expect("valid vpower pack");
            BatteryReadback { stamp: HostReadStamp { started: now, wake_epoch: 7 }, battery: pack }
                .qam_at(now, 7).expect("current worker sample")
        };
        let without = project(None);
        assert_eq!((without.percent, without.direction, without.seconds), (Some(56), Some(true), None));
        let with = project(Some("1140"));
        assert_eq!((with.percent, with.direction, with.seconds), (Some(56), Some(true), Some(1140)));
    }

    #[test]
    fn host_load_rejects_unbounded_or_stale_samples() {
        let ticks = super::cpu_ticks("cpu 1 2 3 4 5 6 7 8 100 200").unwrap();
        let later = [2, 2, 4, 5, 6, 6, 7, 8];
        assert_eq!(super::cpu_load(ticks, later), Some(50.0));
        for raw in ["NaN %", "inf", "-1 %", "101", "101 100", "0 0", "1 2 3"] {
            assert_eq!(super::gpu_load(raw), None);
        }
        assert_eq!(super::gpu_load("45 100"), Some(45.0));
        assert_eq!(super::gpu_load("0 %"), Some(0.0));
        let t = std::time::Instant::now();
        let mut cache = super::HostLoad::default();
        let stamp = |started| super::HostReadStamp { started, wake_epoch: 0 };
        cache.update(stamp(t), Some(ticks), None);
        cache.update(stamp(t + std::time::Duration::from_secs(1)), Some(later), Some(f64::NAN));
        assert_eq!(cache.percent, (Some(50.0), None));
        cache.update(stamp(t + std::time::Duration::from_secs(35)), Some(later), Some(100.0));
        assert_eq!(cache.percent, (None, Some(100.0)));
        assert_eq!(super::cpu_load(later, ticks), None);
        for mw in [1, 49, 250_001, u32::MAX] { assert_eq!(super::watts_mw(mw), None); }
        assert_eq!(super::watts_mw(0), Some(0));
        assert_eq!(super::watts_mw(250_000), Some(250_000));
    }

    #[test]
    fn w45_host_load_revokes_old_probe_values_before_accepting_fresh_readback() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let second = start + Duration::from_secs(1);
        let third = start + Duration::from_secs(2);
        let mut cache = super::HostLoad::default();
        let stamp = |started| super::HostReadStamp { started, wake_epoch: 0 };
        cache.update(stamp(start), Some([0; 8]), Some(64.0));
        assert_eq!(cache.at(start, 0), (None, Some(64.0)));
        cache.update(stamp(second), Some([0, 0, 1, 1, 0, 0, 0, 0]), None);
        assert_eq!(cache.at(second, 0), (Some(50.0), None), "missing GPU does not borrow old data");
        assert_eq!(cache.at(start, 0), (None, None), "a future sample is not fresh");
        assert_eq!(cache.at(second + super::HOST_LOAD_MAX_AGE, 0), (Some(50.0), None));
        assert_eq!(cache.at(second + super::HOST_LOAD_MAX_AGE + Duration::from_nanos(1), 0), (None, None));

        // Losing the physical source clears its baseline as well as visible values.
        cache.clear();
        assert_eq!(cache.at(third, 0), (None, None));
        cache.update(stamp(third), Some([0, 0, 2, 2, 0, 0, 0, 0]), Some(0.0));
        assert_eq!(cache.at(third, 0), (None, Some(0.0)), "first new CPU reading has no prior delta");
    }

    #[test]
    fn frame_intervals_use_adjacent_timestamps_and_w09_nearest_rank() {
        let stats = super::SystemStatus::joined_interval_stats(&[1, 1_000_001, 3_000_001, 7_000_001, 15_000_001]).unwrap();
        assert_eq!([stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.max_ms],
            [Some(2.0), Some(8.0), Some(8.0), Some(8.0)]);
        for bad in [[1, 1, 2], [2, 1, 3], [0, 1, 2], [1, 2, 10_000_000_003]] {
            assert!(super::SystemStatus::joined_interval_stats(&bad).is_none());
        }
    }

    use super::*;

    #[test]
    fn battery_normalizes_now_and_zero_or_absent_fallback_and_rejects_wrap() {
        let sample = |power: Option<&str>, current: &str, state: &str| {
            let mut row = format!("POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS={state}\n\
                POWER_SUPPLY_VOLTAGE_NOW=3700000\nPOWER_SUPPLY_CURRENT_NOW={current}\nPOWER_SUPPLY_TEMP=321");
            if let Some(p) = power { row.push_str(&format!("\nPOWER_SUPPLY_POWER_NOW={p}")); }
            sysfs_supplies([Some(row.as_str())]).pack_readout()
        };
        assert_eq!(sample(Some("7400000"), "1000000", "Discharging").terminal_watts, Some(7.4));
        for power in [None, Some("0")] {
            assert_eq!(sample(power, "-2000000", "Charging").terminal_watts, Some(7.4));
            assert_eq!(sample(power, "-2000000", "Charging").system_power_watts, None);
        }
        assert_eq!(sample(Some("4294967295"), "2000000", "Discharging").terminal_watts, None);
        assert_eq!(sample(None, "4294967295", "Discharging").terminal_watts, None);
        assert_eq!(sample(Some("0"), "0", "Full").terminal_watts, Some(0.0));
        assert_eq!(sample(Some("0"), "0", "Full").charging, None);
        let charging_ac = PackReadout::new(Some(7400), None, Some(true), Some(true));
        assert_eq!(charging_ac.system_power_watts, None);
        assert_eq!(PackReadout::new(Some(7400), None, Some(false), Some(false)).system_power_watts, Some(7.4));
    }

    const ODIN_FULL: &str = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS=Full\nPOWER_SUPPLY_CAPACITY=100\nPOWER_SUPPLY_VOLTAGE_NOW=4300000\nPOWER_SUPPLY_CURRENT_NOW=-3662\nPOWER_SUPPLY_TEMP=320";
    const ODIN_USB: &str = "POWER_SUPPLY_NAME=qcom-battmgr-usb\nPOWER_SUPPLY_TYPE=USB_PD\nPOWER_SUPPLY_ONLINE=1\nPOWER_SUPPLY_VOLTAGE_NOW=8682000\nPOWER_SUPPLY_CURRENT_NOW=559000";

    #[test]
    fn full_pack_displays_online_input_and_never_sums_aliases() {
        let other = "POWER_SUPPLY_NAME=usb\nPOWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=1\nPOWER_SUPPLY_POWER_NOW=9000000";
        for rows in [[ODIN_FULL, other, ODIN_USB], [ODIN_USB, other, ODIN_FULL]] {
            let sample = sysfs_supplies(rows.map(Some));
            let Battery::Present { charge, details, .. } = sample else { panic!("missing pack"); };
            assert_eq!(details.power_mw, None); // only a 16 mW residual at the terminals
            assert_eq!(details.display_mw(charge), Some(4853));
            let pack = sample.pack_readout();
            assert_eq!(pack.ac_input_watts, Some(4.853));
            assert_eq!(pack.system_power_watts, Some(4.853));
            assert!(pack.text().unwrap().contains("4.9\u{00a0}W"));
        }
        for (from, to) in [("ONLINE=1", "ONLINE=0"), ("TYPE=USB_PD", "TYPE=Wireless"),
            ("CURRENT_NOW=559000", "CURRENT_NOW=4294967295"), ("ONLINE=1", "ONLINE=1\nPOWER_SUPPLY_SCOPE=Device")] {
            let row = ODIN_USB.replace(from, to);
            assert_eq!(sysfs_supplies([Some(ODIN_FULL), Some(&row)]).pack_readout().system_power_watts, None);
        }
        for state in ["Charging", "Discharging", "Unknown"] {
            let pack = ODIN_FULL.replace("STATUS=Full", &format!("STATUS={state}"));
            let sample = sysfs_supplies([Some(pack.as_str()), Some(ODIN_USB)]).pack_readout();
            assert_eq!(sample.system_power_watts, None);
        }
    }

    #[test]
    fn fallback_supply_rechecks_online_and_does_not_use_advertised_limits() {
        let mut reads = 0;
        let sample = |key: &str| match key {
            "online" => Some("1"), "voltage_now" => Some("8682000"), "current_now" => Some("559000"), _ => None
        }.map(str::to_owned);
        let row = ExternalInput::fallback_row("qcom-battmgr-usb", "USB_C", sample).unwrap();
        assert_eq!(sysfs_supplies([Some(ODIN_FULL), Some(&row)]).pack_readout().system_power_watts, Some(4.853));
        assert!(ExternalInput::fallback_row("usb", "USB", |key| {
            if key == "online" { reads += 1; if reads > 1 { return Some("0".into()); } }
            sample(key)
        }).is_none());
    }

    #[test]
    fn missing_attributes_are_supplemented_only_for_one_coherent_system_pack() {
        let row = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_POWER_NOW=0";
        let get = |key: &str| match key {
            "status" => Some("Charging".to_owned()), "voltage_now" => Some("3700000".to_owned()),
            "current_now" => Some("-2000000".to_owned()), "temp" => Some("321".to_owned()), _ => None,
        };
        let added = supplement_pack_fields(row, get);
        let pack = sysfs_supplies([Some(added.as_ref())]).pack_readout();
        assert_eq!((pack.terminal_watts, pack.temp_tenths_c), (Some(7.4), Some(321)));
        let mut reads = 0;
        let changed = supplement_pack_fields(row, |key| {
            if key == "status" { reads += 1; if reads == 2 { return Some("Full".into()); } }
            get(key)
        });
        assert_eq!(changed, row);
        let peripheral = row.replace("NAME=battery", "NAME=mouse");
        assert_eq!(supplement_pack_fields(&peripheral, |_| panic!("peripheral read")), peripheral);
    }

    fn m57m_hud(row: &str, phase: &str, ac: &str, eta: Option<&str>) -> HudBatteryValues {
        let sysfs = sysfs_supplies([Some(row)]);
        let pack = sample_worker_pack(sysfs, |key| match key {
            "ac_status" => Some(ac),
            "battery_status" => Some(phase),
            "battery_percent" => Some("37"),
            "secs_until_battery_full" if phase == "Charging" => eta,
            "secs_until_shutdown_request" if phase == "Discharging" => eta,
            _ => None,
        }.map(str::to_owned), || None);
        let started = Instant::now();
        BatteryReadback { stamp: HostReadStamp { started, wake_epoch: 7 }, battery: pack }
            .hud_at(started, 7).expect("known pack with current ticket").0
    }

    #[test]
    fn m57m_partial_event_never_mixes_old_voltage_or_current_with_fresh_partner() {
        for (phase, ac, old) in [
            ("Charging", "1", "POWER_SUPPLY_VOLTAGE_NOW=4200000"),
            ("Discharging", "0", "POWER_SUPPLY_CURRENT_NOW=1000000"),
        ] {
            let row = format!("POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS={phase}\n{old}");
            let supplemental = supplement_pack_fields(&row, |key| match key {
                "status" => Some(phase),
                "voltage_now" => Some("3700000"),
                "current_now" => Some("-2000000"),
                _ => None,
            }.map(str::to_owned));
            let view = m57m_hud(&supplemental, phase, ac, Some("89"));
            assert_eq!(view.pack.terminal_watts, Some(7.4), "{phase}: only the new pair is coherent");
            assert_eq!(view.pack.system_power_watts, (phase == "Discharging").then_some(7.4));
            assert_eq!(view.pack.charging, Some(phase == "Charging"));
            assert_eq!((view.eta_mins, view.eta_charging), (Some(1), Some(phase == "Charging")));
        }
    }

    #[test]
    fn m57m_incomplete_or_wrong_unit_fresh_pair_cannot_publish_old_power() {
        let row = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\n\
                   POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_VOLTAGE_NOW=4200000";
        for raw_volts in [None, Some("3700")] {
            let supplemented = supplement_pack_fields(row, |key| match key {
                "status" => Some("Discharging"),
                "voltage_now" => raw_volts,
                "current_now" => Some("2000000"),
                _ => None,
            }.map(str::to_owned));
            let view = m57m_hud(&supplemented, "Discharging", "0", None);
            assert_eq!((view.pack.terminal_watts, view.pack.system_power_watts), (None, None));
            assert_eq!((view.eta_mins, view.eta_charging), (None, None));
        }
    }

    #[test]
    fn m57m_phase_change_drops_partial_values_but_coherent_zero_reaches_hud() {
        let row = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\n\
                   POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_VOLTAGE_NOW=4200000";
        let mut status_reads = 0;
        let transition = supplement_pack_fields(row, |key| match key {
            "status" => {
                status_reads += 1;
                Some(if status_reads == 1 { "Discharging" } else { "Charging" })
            }
            "voltage_now" => Some("3700000"),
            "current_now" => Some("0"),
            _ => None,
        }.map(str::to_owned));
        assert_eq!(transition, row);
        let stale = m57m_hud(&transition, "Charging", "1", Some("4294967295"));
        assert_eq!((stale.pack.terminal_watts, stale.eta_mins, stale.eta_charging), (None, None, None));

        let zero = supplement_pack_fields(row, |key| match key {
            "status" => Some("Discharging"), "voltage_now" => Some("3700000"),
            "current_now" => Some("0"), _ => None,
        }.map(str::to_owned));
        let valid = m57m_hud(&zero, "Discharging", "0", Some("1"));
        assert_eq!((valid.pack.terminal_watts, valid.pack.system_power_watts), (Some(0.0), Some(0.0)));
        assert_eq!((valid.eta_mins, valid.eta_charging), (Some(1), Some(false)));
    }

    #[test]
    fn m57m_rolled_back_capacity_and_eta_sentinels_do_not_become_live_samples() {
        let base_row = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\n\
                        POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_ENERGY_NOW=99\n\
                        POWER_SUPPLY_ENERGY_EMPTY=100\nPOWER_SUPPLY_ENERGY_FULL=200\n\
                        POWER_SUPPLY_POWER_NOW=4294967295\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG=65535\n\
                        POWER_SUPPLY_TIME_TO_FULL_NOW=12";
        let started = Instant::now();
        let current = BatteryReadback { stamp: HostReadStamp { started, wake_epoch: 4 },
            battery: sysfs_supplies([Some(base_row)]) };
        let view = current.hud_at(started, 4).unwrap().0;
        assert_eq!((view.percent, view.eta_mins, view.pack.terminal_watts), (None, None, None));
        let older = format!("{base_row}\nPOWER_SUPPLY_CAPACITY=85\nPOWER_SUPPLY_TIME_TO_EMPTY_NOW=120");
        let mut slot = Some(current);
        accept_battery_readback(&mut slot, BatteryReadback {
            stamp: HostReadStamp { started: started - Duration::from_millis(1), wake_epoch: 4 },
            battery: sysfs_supplies([Some(older.as_str())]),
        });
        assert_eq!(slot.unwrap().hud_at(started, 4).unwrap().0, view);
        let paired = format!("{base_row}\nPOWER_SUPPLY_CHARGE_NOW=7\n\
                              POWER_SUPPLY_CHARGE_EMPTY=7\nPOWER_SUPPLY_CHARGE_FULL=99");
        let clean = BatteryReadback { battery: sysfs_supplies([Some(paired.as_str())]), ..current }
            .hud_at(started, 4).unwrap().0;
        assert_eq!((clean.percent, clean.eta_mins), (Some(0.0), None));
    }

}

#[cfg(test)]
mod low_battery_direction_tests {
    use super::{Battery, Charge, Details, Health, SystemStatus};

    #[test]
    fn m55i_alert_direction_requires_recovery_evidence_without_changing_power_policy() {
        for (charge, ac, direction, alert) in [
            (Charge::Discharging, Some(false), Some(true), Some(true)),
            (Charge::Discharging, Some(true), Some(true), Some(true)),
            (Charge::Discharging, None, Some(true), Some(true)),
            (Charge::Stopped, Some(false), Some(false), None),
            (Charge::Stopped, Some(true), Some(false), None),
            (Charge::Stopped, None, Some(false), None),
            (Charge::Unknown, Some(false), None, None),
            (Charge::Unknown, Some(true), None, None),
            (Charge::Charging, Some(false), Some(false), None),
            (Charge::Full, Some(false), Some(false), None),
            (Charge::Charging, Some(true), Some(false), Some(false)),
            (Charge::Full, Some(true), Some(false), Some(false)),
            (Charge::Charging, None, Some(false), Some(false)),
            (Charge::Full, None, Some(false), Some(false)),
        ] {
            let mut status = SystemStatus::default();
            Health {
                battery: Battery::Present {
                    percent: Some(5),
                    charge,
                    details: Details { vpower_ac: ac, ..Details::default() },
                },
                ..Health::default()
            }.apply(&mut status);
            assert_eq!(status.battery_percent, Some(5));
            assert_eq!(status.battery_discharge_direction(), direction);
            assert_eq!(status.battery_alert_discharge_direction(), alert);
            if let Some(ac) = ac {
                assert_eq!(status.on_ac_power(), Some(ac));
            }
        }
    }

    #[test]
    fn m55i_alert_cycle_preserves_cancel_across_stopped_and_recovers_only_with_charge() {
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction as A, BatteryAlertLevel as L, BatteryGuard,
        };
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let mut guard = BatteryGuard::default();
        let tick = |guard: &mut BatteryGuard, n, charge, ac| {
            let mut status = SystemStatus::default();
            Health {
                battery: Battery::Present {
                    percent: Some(5), charge,
                    details: Details { vpower_ac: ac, ..Details::default() },
                },
                ..Health::default()
            }.apply(&mut status);
            let t = now + Duration::from_secs(n);
            // Same evidence contract as the app alert entry; no device actions.
            match status.battery_alert_discharge_direction() {
                Some(known) => guard.update(t, status.battery_percent, known),
                None => guard.update(t, None, false),
            }
        };
        assert_eq!(tick(&mut guard, 0, Charge::Discharging, Some(false)), A::Toast(L::Critical5));
        assert_eq!(tick(&mut guard, 1, Charge::Discharging, Some(false)), A::StartCriticalCountdown { secs_remaining: 15 });
        assert!(guard.cancel_countdown());
        for (n, phase, ac) in [
            (2, Charge::Stopped, Some(false)), (4, Charge::Unknown, Some(false)),
            (6, Charge::Stopped, None), (8, Charge::Charging, Some(false)),
            (10, Charge::Full, Some(false)), (12, Charge::Stopped, Some(true)),
        ] {
            assert_eq!(tick(&mut guard, n, phase, ac), A::None);
            assert_eq!(tick(&mut guard, n + 1, Charge::Discharging, Some(false)), A::None);
        }
        assert_eq!(guard.countdown_remaining_secs(now + Duration::from_secs(20)), None);
        assert_eq!(tick(&mut guard, 21, Charge::Charging, Some(true)), A::None);
        assert_eq!(tick(&mut guard, 22, Charge::Discharging, Some(false)), A::Toast(L::Critical5));
        assert_eq!(tick(&mut guard, 23, Charge::Discharging, Some(false)), A::StartCriticalCountdown { secs_remaining: 15 });
        assert_eq!(tick(&mut guard, 37, Charge::Discharging, Some(false)), A::None);
        assert_eq!(tick(&mut guard, 38, Charge::Discharging, Some(false)), A::TriggerCriticalSleep);
        assert!(guard.permits_pending_sleep(Some(5), Some(true)));
        assert!(!guard.permits_pending_sleep(Some(5), None));
        assert_eq!(tick(&mut guard, 39, Charge::Stopped, Some(false)), A::None);
        assert_eq!(tick(&mut guard, 40, Charge::Discharging, Some(false)), A::None);
        assert_eq!(guard.countdown_remaining_secs(now + Duration::from_secs(40)), None);
    }

    #[test]
    fn w52_battery_direction_evidence_is_independent_of_real_level_and_ac() {
        for (charge, expected) in [
            (Charge::Unknown, None),
            (Charge::Discharging, Some(true)),
            (Charge::Charging, Some(false)),
            (Charge::Stopped, Some(false)),
            (Charge::Full, Some(false)),
        ] {
            let mut status = SystemStatus::default();
            // Independent evidence of online power is not a read of pack direction.
            let details = Details {
                vpower_ac: Some(true),
                ..Details::default()
            };
            Health {
                battery: Battery::Present {
                    percent: Some(5),
                    charge,
                    details,
                },
                ..Health::default()
            }
            .apply(&mut status);
            assert_eq!(status.battery_percent, Some(5));
            assert_eq!(status.on_ac_power(), Some(true));
            assert_eq!(status.battery_discharge_direction(), expected);
            assert_eq!(status.battery_discharging(), expected == Some(true));
        }

        for battery in [Battery::Unknown, Battery::Absent] {
            let mut status = SystemStatus::default();
            Health {
                battery,
                ..Health::default()
            }
            .apply(&mut status);
            assert_eq!(status.battery_percent, None);
            assert_eq!(status.battery_discharge_direction(), None);
            assert!(!status.battery_discharging());
        }
    }
}

#[cfg(test)]
#[test]
fn w52_bluetooth_readback_agrees_with_header_on_independent_health_and_unknown() {
    use super::controls::RadioState;
    let mut sys = SystemStatus::default();
    let readback = sys.bluetooth_readback();
    assert_eq!(readback.checked(), None);
    assert_eq!(sys.header_bluetooth_readback(), (false, false));
    // Current independent health can prove power/connection while a
    // separate audio worker is loading, or radio controls are unknown.
    sys.controls.loading = true;
    sys.controls.radios.bluetooth = RadioState::Unknown;
    sys.health.bluetooth = Bluetooth { power: BluetoothPower::On,
        connected_devices: vec!["synthetic-pad".into()] };
    let readback = sys.bluetooth_readback();
    assert_eq!(readback.checked(), Some(true));
    assert_eq!(readback.header(), (true, true));
    assert_eq!(sys.header_bluetooth_readback(), readback.header());
    assert!(sys.bluetooth_detail().contains("synthetic-pad"));
    // A fresh raw On alone does not prove any device is connected.
    sys.controls.radios.bluetooth = RadioState::On;
    sys.health.bluetooth.power = BluetoothPower::Unknown;
    let readback = sys.bluetooth_readback();
    assert_eq!(readback.checked(), Some(true));
    assert_eq!(readback.header(), (true, false));
    assert_eq!(sys.bluetooth_detail(), t!("On"));
    // Explicit Off and Unavailable beat old positive health.
    sys.health.bluetooth.power = BluetoothPower::On;
    sys.controls.radios.bluetooth = RadioState::Off;
    assert_eq!(sys.bluetooth_readback().checked(), Some(false));
    assert_eq!(sys.header_bluetooth_readback(), (false, false));
    assert_eq!(sys.bluetooth_detail(), t!("Off"));
    sys.controls.radios.bluetooth = RadioState::Unavailable;
    assert!(sys.bluetooth_readback().unavailable());
    assert_eq!(sys.bluetooth_readback().checked(), None);
    assert_eq!(sys.header_bluetooth_readback(), (false, false));
    sys.controls.unavailable = true;
    sys.controls.radios.bluetooth = RadioState::On;
    assert!(sys.bluetooth_readback().unavailable());
    assert_eq!(sys.bluetooth_readback().checked(), None);
    assert_eq!(sys.header_bluetooth_readback(), (false, false));
    // Freshly retired broker snapshot must never reuse old projected power.
    sys = SystemStatus::default();
    assert_eq!(sys.bluetooth_readback().checked(), None);
    assert_eq!(sys.header_bluetooth_readback(), (false, false));
    assert_eq!(sys.bluetooth_detail(), t!("Unknown"));
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod charging_eta_tests {
    #[test]
    fn vpower_uses_directional_eta_and_rejects_invalid_primary_data() {
        let get = |k: &str| match k {
            "ac_status" => Some("0".to_owned()), "battery_percent" => Some("83".to_owned()),
            "battery_status" => Some("Discharging".to_owned()),
            "secs_until_shutdown_request" => Some("120".to_owned()),
            "secs_until_battery_full" => Some("900".to_owned()), _ => None
        };
        assert!(matches!(super::vpower_sample(get, super::Battery::Unknown),
            Some(super::Battery::Present { percent: Some(83), details: super::Details { seconds: Some(120), vpower_ac: Some(false), .. }, .. })));
        assert!(super::vpower_sample(|key| if key == "battery_percent" { Some("101".into()) } else { get(key) }, super::Battery::Unknown).is_none());
    }

    use super::*;

    #[test]
    fn w52_cached_full_is_not_inferred_from_percent_or_unplugged_state() {
        let mut state=SystemStatus::default();
        assert!(!state.header_battery_full());
        for (charge,pct,ac,expected) in [
            (Charge::Full,80,Some(true),true), (Charge::Full,100,None,true),
            (Charge::Full,100,Some(false),false), (Charge::Charging,100,Some(true),false),
            (Charge::Discharging,100,Some(false),false), (Charge::Unknown,100,None,false),
        ] {
            state.health.battery=Battery::Present {
                charge,percent:Some(pct),details:Details{vpower_ac:ac,..Default::default()},
            };
            assert_eq!(state.header_battery_full(),expected);
        }
    }

    #[test]
    fn eta_probe_uses_idle_and_negative_cache_without_delaying_active_refresh() {
        let t = Instant::now();
        let mut cache = ChargingEtaCache::default();
        assert!(cache.claim_probe(t, false));
        assert!(!cache.claim_probe(t, true)); // never duplicate an active worker
        cache.in_flight = false;
        cache.last_probe = Some(t);
        assert!(!cache.claim_probe(t + Duration::from_secs(20), true)); // missing helper
        cache.eta_secs = Some(300);
        assert!(!cache.claim_probe(t + Duration::from_secs(51), false)); // idle
        assert!(cache.claim_probe(t + Duration::from_secs(51), true));
        cache.in_flight = false;
        cache.last_probe = Some(t + Duration::from_secs(51));
        assert!(cache.claim_probe(t + Duration::from_secs(111), false)); // long wake gap
    }

    #[test]
    fn w36b_eta_wakes_on_changed_publication_only() {
        let now = Instant::now();
        let mut cache = ChargingEtaCache::default();
        assert!(!cache.finish(0, now, None));
        assert!(cache.finish(0, now, Some(99)));
        assert!(!cache.finish(0, now, Some(99)));
        assert!(!cache.finish(9, now, None));
        assert!(cache.finish(0, now, None));
        assert!(!cache.finish(0, now, None));
    }

    #[test]
    fn late_eta_worker_cannot_publish_across_wake_with_frozen_monotonic_time() {
        let t = Instant::now();
        let mut cache = ChargingEtaCache::default();
        assert!(cache.claim_probe(t, false));
        cache.enter_epoch(1);
        assert!(!cache.claim_probe(t, false));
        cache.finish(0, t, Some(600));
        assert_eq!(cache.eta_secs, None);
        assert!(cache.claim_probe(t, false));
        cache.finish(1, t, Some(59));
        assert_eq!(cache.eta_secs, Some(59));
    }

    #[test]
    fn parse_charging_eta_accepts_valid_minutes_and_formatted_durations() {
        assert_eq!(parse_charging_eta_output("45"), Some(2700));
        assert_eq!(parse_charging_eta_output(" 90 \n"), Some(5400));
        assert_eq!(parse_charging_eta_output("45m"), Some(2700));
        assert_eq!(parse_charging_eta_output("45 min"), Some(2700));
        assert_eq!(parse_charging_eta_output("1h 30m"), Some(5400));
        assert_eq!(parse_charging_eta_output("2h"), Some(7200));
        assert_eq!(parse_charging_eta_output("1:30"), Some(5400));
        assert_eq!(parse_charging_eta_output("minutes=35"), Some(2100));
        assert_eq!(parse_charging_eta_output("eta_secs=1800"), Some(1800));
        assert_eq!(parse_charging_eta_output("{\"minutes\": 25}"), Some(1500));
        assert_eq!(parse_charging_eta_output("{\"eta_secs\": 3600}"), Some(3600));
    }

    #[test]
    fn parse_charging_eta_rejects_empty_malformed_and_wraparound_sentinels() {
        assert_eq!(parse_charging_eta_output(""), None);
        assert_eq!(parse_charging_eta_output("   \n"), None);
        assert_eq!(parse_charging_eta_output("0"), None);
        assert_eq!(parse_charging_eta_output("-15"), None);
        assert_eq!(parse_charging_eta_output("N/A"), None);
        assert_eq!(parse_charging_eta_output("unknown"), None);
        assert_eq!(parse_charging_eta_output("--"), None);
        assert_eq!(parse_charging_eta_output("65535"), None);
        assert_eq!(parse_charging_eta_output("4294967295"), None);
        assert_eq!(parse_charging_eta_output("eta_secs=65535"), None);
        assert_eq!(parse_charging_eta_output("eta_secs=4294967295"), None);
        assert_eq!(parse_charging_eta_output("99999999"), None);
        assert_eq!(parse_charging_eta_output("1:75"), None);
        assert_eq!(parse_charging_eta_output("garbage text"), None);
        let oversized = "1".repeat(600);
        assert_eq!(parse_charging_eta_output(&oversized), None);
    }
}
