//! Read-only Odin telemetry. No service, account or wireless profile identifiers.
use super::SystemStatus;
use i18n::t;
use std::time::{Duration, Instant};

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
            "not charging" => Self::Stopped,
            _ => Self::Unknown,
        }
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
    },
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wifi {
    #[default]
    Unknown,
    Connected,
    Disconnected,
    Connecting,
    Unavailable,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Health {
    pub battery: Battery,
    pub wifi: Wifi,
}

impl Health {
    pub fn apply(self, status: &mut SystemStatus) {
        status.health = self;
        status.battery_percent = match self.battery {
            Battery::Present { percent, .. } => percent,
            _ => None,
        };
        status.battery_charging = matches!(self.battery, Battery::Present { charge: Charge::Charging, .. });
    }
    pub fn incomplete(self) -> bool {
        matches!(
            self.battery,
            Battery::Unknown
                | Battery::Present { percent: None, .. }
                | Battery::Present { charge: Charge::Unknown, .. }
        ) || self.wifi == Wifi::Unknown
    }
}

impl SystemStatus {
    /// Uncertain telemetry never resembles a full or actively charging pack.
    pub(crate) fn battery_badge(&self, bolt: &str) -> Option<String> {
        let (pct, charge) = match self.health.battery {
            Battery::Absent => return None,
            Battery::Unknown => return Some("—%".into()),
            Battery::Present { percent, charge } => (percent, charge),
        };
        let level = pct.map_or_else(|| "—%".into(), |v| format!("{v}%"));
        Some(match charge {
            Charge::Charging => format!("{bolt} {level}"),
            Charge::Unknown if pct.is_some() => format!("{level} ?"),
            _ => level,
        })
    }

    pub(crate) fn battery_detail(&self) -> String {
        match self.health.battery {
            Battery::Unknown => t!("Battery unavailable").into(),
            Battery::Absent => t!("No system battery").into(),
            Battery::Present { percent, charge } => {
                let state = match charge {
                    Charge::Charging => t!("Charging"),
                    Charge::Full => t!("Fully charged"),
                    Charge::Stopped => t!("Not charging"),
                    Charge::Discharging => t!("Discharging"),
                    Charge::Unknown => t!("Charge status unknown"),
                };
                let level = percent.map_or_else(|| t!("Level unknown").to_string(), |p| format!("{p}%"));
                format!("{level} · {state}")
            }
        }
    }

    pub(crate) fn wifi_detail(&self) -> &'static str {
        match self.health.wifi {
            Wifi::Connected => t!("Connected"),
            Wifi::Disconnected => t!("Disconnected"),
            Wifi::Connecting => t!("Connecting…"),
            Wifi::Unavailable => t!("Adapter unavailable"),
            Wifi::Unknown => t!("Unknown"),
        }
    }

    /// A connectivity glyph, not an estimate of signal strength or Internet access.
    pub(crate) fn paint_wifi(&self, p: &egui::Painter, right: egui::Pos2, s: f32, color: egui::Color32) -> f32 {
        use egui::{Shape, Stroke, vec2};
        if !matches!(self.health.wifi, Wifi::Connected | Wifi::Disconnected) {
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
        if self.health.wifi == Wifi::Disconnected {
            p.line_segment([center + vec2(-10.0, -16.0) * s, center + vec2(9.0, 1.0) * s], stroke);
        }
        24.0 * s
    }
}

// Only TYPE and STATE. nmcli must never be asked for SSIDs, active profiles,
// credentials, IPs, scans or connectivity tests.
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

fn percent<'a>(get: &impl Fn(&str) -> Option<&'a str>) -> Option<u8> {
    if let Some(pct) = get("CAPACITY").and_then(|s| s.parse::<u8>().ok()).filter(|p| *p <= 100) {
        return Some(pct);
    }
    for (now, full) in [("ENERGY_NOW", "ENERGY_FULL"), ("CHARGE_NOW", "CHARGE_FULL")] {
        let num = |s: &str| get(s)?.parse::<u64>().ok().map(u128::from);
        if let (Some(n), Some(d)) = (num(now), num(full))
            && d > 0
            && n <= d
        {
            return Some(((100 * n + d / 2) / d) as u8);
        }
    }
    None
}

pub(super) fn supplies<'a>(samples: impl IntoIterator<Item = Option<&'a str>>) -> Battery {
    let mut fallback = Battery::Absent;
    let mut best = None;
    let mut ambiguous = false;
    for sample in samples {
        let Some(row) = sample else {
            fallback = Battery::Unknown;
            continue;
        };
        let get = |key: &str| {
            row.lines().find_map(|line| {
                let (k, v) = line.strip_prefix("POWER_SUPPLY_")?.split_once('=')?;
                (key == k).then_some(v.trim())
            })
        };
        let Some(kind) = get("TYPE") else {
            fallback = Battery::Unknown;
            continue;
        };
        if kind.is_empty() {
            fallback = Battery::Unknown;
            continue;
        }
        if !kind.eq_ignore_ascii_case("battery") {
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
            let conventional = matches!(name.as_str(), "battery" | "bms" | "main-battery" | "qcom-battery")
                || name.strip_prefix("bat").is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
            if !conventional {
                fallback = Battery::Unknown;
                continue;
            }
        }
        let level = percent(&get);
        let charge = Charge::parse(get("STATUS").unwrap_or_default());
        let value = Battery::Present { percent: level, charge };
        let primary = get("NAME").is_some_and(|n| n.eq_ignore_ascii_case("battery") || n.eq_ignore_ascii_case("BAT0"));
        // A peripheral with a readable level must not replace an explicit
        // system battery just because its fuel gauge is still starting up.
        let rank = (system, level.is_some(), primary, charge != Charge::Unknown);
        match best {
            Some((old, prev)) if old == rank => ambiguous |= prev != value,
            Some((old, _)) if old > rank => {}
            _ => {
                best = Some((rank, value));
                ambiguous = false;
            }
        }
    }
    if ambiguous {
        return Battery::Unknown;
    }
    best.map_or(fallback, |(_, battery)| battery)
}

/// One retry after a missing reading. Then wait for normal cache expiry or
/// an explicit refresh, without creating an idle polling loop.
#[derive(Default)]
pub(super) struct Refresh {
    pub last: Option<Instant>,
    retry: bool,
    retried: bool,
}

impl Refresh {
    pub fn finish(&mut self, now: Instant, incomplete: bool) {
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

#[cfg(test)]
mod tests;
