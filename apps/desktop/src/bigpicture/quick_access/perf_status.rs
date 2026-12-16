//! Strictly read-only Quick Access "Performance & Display" telemetry status panel.
//!
//! Displays live host telemetry when the Performance tab is visible:
//! - Battery %, charge state, estimated wattage and remaining time
//! - CPU and GPU temperatures
//! - Display mode (120Hz internal panel vs docked external) and HDR status
//! - Compositor and direct-scanout status (Sway Vulkan / KWin Wayland / etc.)
//! - Active / installed Decky plugins count
//!
//! Zero sysfs/hardware/NPU power writes (`Odin3 NPU Power 0.1.1` stays 100% read-only).
//! Zero polling, background work, or repaints when Quick Access is closed or another
//! tab is active, preserving full game direct scanout.

use super::{BigPicture, DrawerRows, Frame, paint, qa_id};
use egui::{Align2, pos2, vec2};
use i18n::t;
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, task::JoinHandle};
use ui::{icons, widgets as w};

const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const MIN_REPAINT_DELAY: Duration = Duration::from_millis(100);
#[cfg(target_os = "linux")]
const MAX_SYSFS_BYTES: usize = 8 * 1024;
#[cfg(target_os = "linux")]
const MAX_POWER_SUPPLIES: usize = 32;
#[cfg(target_os = "linux")]
const MAX_THERMAL_ZONES: usize = 128;
#[cfg(target_os = "linux")]
const MAX_HWMON_DEVS: usize = 64;
#[cfg(target_os = "linux")]
const MAX_DRM_CONNECTORS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Lifecycle {
    /// Tab is not visible (QAM closed or another section active). No task, no timer.
    #[default]
    Dormant,
    /// One-shot async read-only telemetry collection is in flight.
    Refreshing,
    /// Snapshot is displayed; next refresh waits for TTL or explicit user refresh.
    Ready,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChargeState {
    #[default]
    Unknown,
    Charging,
    Discharging,
    Full,
    NotCharging,
}

impl ChargeState {
    #[cfg(any(test, target_os = "linux"))]
    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BatteryTelemetry {
    pub percent: Option<u8>,
    pub state: ChargeState,
    /// Instantaneous power magnitude in milliwatts (50..=150_000 mW).
    pub power_mw: Option<u32>,
    /// Directional time estimate in seconds (to empty when discharging, to full when charging).
    pub remaining_secs: Option<u32>,
    /// Battery pack temperature in tenths of °C (e.g. 342 = 34.2 °C).
    pub temp_tenths_c: Option<i16>,
    pub fault: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ThermalTelemetry {
    /// CPU package / hot-spot temperature in tenths of °C.
    pub cpu_tenths_c: Option<i16>,
    /// GPU temperature in tenths of °C.
    pub gpu_tenths_c: Option<i16>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum DisplayTopology {
    #[default]
    Unknown,
    Internal {
        refresh_mhz: Option<u32>,
    },
    DockedExternal {
        connector: Option<String>,
        refresh_mhz: Option<u32>,
    },
    Dual {
        refresh_mhz: Option<u32>,
    },
    Virtual,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HdrStatus {
    #[default]
    Unknown,
    Active,
    Off,
    CapableUnknown,
    NotDetected,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DisplayTelemetry {
    pub topology: DisplayTopology,
    pub hdr: HdrStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CompositorKind {
    SwayVulkan,
    SwayGles2,
    SwayWayland,
    KwinWayland,
    Gamescope,
    Hyprland,
    Wayland,
    X11,
    Windows,
    MacOs,
    #[default]
    Unknown,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DirectScanoutStatus {
    #[default]
    Unavailable,
    NoRecentFrames,
    Virtual(u8),
    Unconfirmed,
    Composited { frames: u8 },
    Partial { confirmed: u8, frames: u8 },
    Active { confirmed: u8, frames: u8 },
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DeckyPluginsStatus {
    #[default]
    Unavailable,
    /// Verified against Decky Loader runtime via the Decky tab snapshot.
    Verified { active: usize, total: usize },
    /// Read-only local manifest count only (Decky Loader frontend slot untouched).
    InstalledLocal { installed: usize },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TelemetrySnapshot {
    pub battery: BatteryTelemetry,
    pub thermals: ThermalTelemetry,
    pub display: DisplayTelemetry,
    pub compositor: CompositorKind,
    pub scanout: DirectScanoutStatus,
    pub decky: DeckyPluginsStatus,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThermalDomain {
    Cpu,
    Gpu,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug)]
struct DrmConnector<'a> {
    name: &'a str,
    connected: bool,
    enabled: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default)]
struct CompositorEnv<'a> {
    xdg_current_desktop: Option<&'a str>,
    xdg_session_desktop: Option<&'a str>,
    wayland_display: Option<&'a str>,
    swaysock: Option<&'a str>,
    aurora_sway_pid: Option<&'a str>,
    aurora_sway_renderer: Option<&'a str>,
    wlr_renderer: Option<&'a str>,
    gamescope_display: Option<&'a str>,
    kde_full_session: Option<&'a str>,
    hyprland_sig: Option<&'a str>,
    x11_display: Option<&'a str>,
    is_windows: bool,
    is_macos: bool,
}

/// Pure compositor detector from environment markers.
fn detect_compositor(env: &CompositorEnv<'_>) -> CompositorKind {
    fn non_empty<'a>(v: Option<&'a str>) -> Option<&'a str> {
        v.map(str::trim).filter(|s| !s.is_empty())
    }
    let desktop_has = |needle: &str| {
        [env.xdg_current_desktop, env.xdg_session_desktop]
            .into_iter()
            .flatten()
            .any(|v| v.to_ascii_lowercase().contains(needle))
    };

    if non_empty(env.gamescope_display).is_some() || desktop_has("gamescope") {
        return CompositorKind::Gamescope;
    }

    if non_empty(env.swaysock).is_some() || non_empty(env.aurora_sway_pid).is_some() || desktop_has("sway") {
        let renderer = non_empty(env.aurora_sway_renderer).or_else(|| non_empty(env.wlr_renderer));
        return match renderer.map(str::to_ascii_lowercase).as_deref() {
            Some("vulkan") => CompositorKind::SwayVulkan,
            Some("gles2") => CompositorKind::SwayGles2,
            _ => CompositorKind::SwayWayland,
        };
    }

    if let Some(wayland) = non_empty(env.wayland_display) {
        if desktop_has("kde")
            || desktop_has("plasma")
            || non_empty(env.kde_full_session).is_some()
            || wayland.to_ascii_lowercase().contains("kwin")
        {
            return CompositorKind::KwinWayland;
        }
        if non_empty(env.hyprland_sig).is_some() || desktop_has("hyprland") {
            return CompositorKind::Hyprland;
        }
        return CompositorKind::Wayland;
    }

    if non_empty(env.x11_display).is_some() {
        return CompositorKind::X11;
    }
    if env.is_windows {
        return CompositorKind::Windows;
    }
    if env.is_macos {
        return CompositorKind::MacOs;
    }
    CompositorKind::Unknown
}

fn detect_compositor_from_env() -> CompositorKind {
    let get = |key: &str| std::env::var(key).ok();
    let xdg_current_desktop = get("XDG_CURRENT_DESKTOP");
    let xdg_session_desktop = get("XDG_SESSION_DESKTOP");
    let wayland_display = get("WAYLAND_DISPLAY");
    let swaysock = get("SWAYSOCK");
    let aurora_sway_pid = get("AURORA_SWAY_PID");
    let aurora_sway_renderer = get("AURORA_SWAY_RENDERER");
    let wlr_renderer = get("WLR_RENDERER");
    let gamescope_display = get("GAMESCOPE_WAYLAND_DISPLAY");
    let kde_full_session = get("KDE_FULL_SESSION");
    let hyprland_sig = get("HYPRLAND_INSTANCE_SIGNATURE");
    let x11_display = get("DISPLAY");
    detect_compositor(&CompositorEnv {
        xdg_current_desktop: xdg_current_desktop.as_deref(),
        xdg_session_desktop: xdg_session_desktop.as_deref(),
        wayland_display: wayland_display.as_deref(),
        swaysock: swaysock.as_deref(),
        aurora_sway_pid: aurora_sway_pid.as_deref(),
        aurora_sway_renderer: aurora_sway_renderer.as_deref(),
        wlr_renderer: wlr_renderer.as_deref(),
        gamescope_display: gamescope_display.as_deref(),
        kde_full_session: kde_full_session.as_deref(),
        hyprland_sig: hyprland_sig.as_deref(),
        x11_display: x11_display.as_deref(),
        is_windows: cfg!(windows),
        is_macos: cfg!(target_os = "macos"),
    })
}

#[cfg(any(test, target_os = "linux"))]
fn uevent_field<'a>(uevent: &'a str, key: &str) -> Option<&'a str> {
    let mut values = uevent.lines().filter_map(|line| {
        let (k, v) = line.strip_prefix("POWER_SUPPLY_")?.split_once('=')?;
        (k == key).then_some(v.trim())
    });
    let first = values.next()?;
    values.all(|v| v == first).then_some(first)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_battery_percent(uevent: &str) -> Option<u8> {
    if let Some(pct) = uevent_field(uevent, "CAPACITY")
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|p| *p <= 100)
    {
        return Some(pct);
    }
    for (now_k, full_k, empty_k) in [
        ("ENERGY_NOW", "ENERGY_FULL", "ENERGY_EMPTY"),
        ("CHARGE_NOW", "CHARGE_FULL", "CHARGE_EMPTY"),
    ] {
        let num = |k: &str| uevent_field(uevent, k)?.parse::<u64>().ok().map(u128::from);
        let bottom = if uevent_field(uevent, empty_k).is_none() {
            Some(0)
        } else {
            num(empty_k)
        };
        if let (Some(now), Some(full), Some(empty)) = (num(now_k), num(full_k), bottom)
            && empty <= now
            && now <= full
            && empty < full
        {
            let span = full - empty;
            return Some(((100 * (now - empty) + span / 2) / span) as u8);
        }
    }
    None
}

#[cfg(any(test, target_os = "linux"))]
fn parse_power_mw(uevent: &str) -> Option<u32> {
    for key in ["POWER_NOW", "POWER_AVG"] {
        if let Some(uw) = uevent_field(uevent, key).and_then(|v| v.parse::<i64>().ok()) {
            let mw = uw.unsigned_abs() / 1000;
            if (50..=150_000).contains(&mw) {
                return Some(mw as u32);
            }
        }
    }
    let uv = uevent_field(uevent, "VOLTAGE_NOW")?.parse::<i64>().ok()?.unsigned_abs();
    let ua = uevent_field(uevent, "CURRENT_NOW")
        .or_else(|| uevent_field(uevent, "CURRENT_AVG"))?
        .parse::<i64>()
        .ok()?
        .unsigned_abs();
    let mw = (u128::from(uv) * u128::from(ua)) / 1_000_000_000;
    (50..=150_000).contains(&mw).then_some(mw as u32)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_remaining_secs(uevent: &str, state: ChargeState, power_mw: Option<u32>) -> Option<u32> {
    let keys = match state {
        ChargeState::Charging => ["TIME_TO_FULL_AVG", "TIME_TO_FULL_NOW"],
        ChargeState::Discharging => ["TIME_TO_EMPTY_AVG", "TIME_TO_EMPTY_NOW"],
        _ => return None,
    };
    if let Some(secs) = keys.into_iter().find_map(|key| {
        uevent_field(uevent, key)?
            .parse::<u32>()
            .ok()
            .filter(|&s| (1..=604_800).contains(&s) && s != 65535)
    }) {
        return Some(secs);
    }

    // Fallback estimation only when instantaneous power is non-trivial (>= 100 mW).
    if power_mw.is_some_and(|mw| mw < 100) {
        return None;
    }

    // Prefer µWh / µW when available, otherwise µAh / µA.
    let power_uw = uevent_field(uevent, "POWER_NOW")
        .or_else(|| uevent_field(uevent, "POWER_AVG"))
        .and_then(|v| v.parse::<i64>().ok())
        .map(i64::unsigned_abs)
        .filter(|&uw| uw >= 100_000);
    if let Some(uw) = power_uw {
        let energy_now = uevent_field(uevent, "ENERGY_NOW").and_then(|v| v.parse::<u64>().ok());
        let energy_full = uevent_field(uevent, "ENERGY_FULL").and_then(|v| v.parse::<u64>().ok());
        let target_uwh = match (state, energy_now, energy_full) {
            (ChargeState::Discharging, Some(now), _) if now > 0 => Some(now),
            (ChargeState::Charging, Some(now), Some(full)) if full > now => Some(full - now),
            _ => None,
        };
        if let Some(uwh) = target_uwh {
            let secs = (u128::from(uwh) * 3600) / u128::from(uw);
            if (1..=604_800).contains(&secs) {
                return Some(secs as u32);
            }
        }
    }

    let current_ua = uevent_field(uevent, "CURRENT_NOW")
        .or_else(|| uevent_field(uevent, "CURRENT_AVG"))
        .and_then(|v| v.parse::<i64>().ok())
        .map(i64::unsigned_abs)
        .filter(|&ua| ua >= 20_000);
    if let Some(ua) = current_ua {
        let charge_now = uevent_field(uevent, "CHARGE_NOW").and_then(|v| v.parse::<u64>().ok());
        let charge_full = uevent_field(uevent, "CHARGE_FULL").and_then(|v| v.parse::<u64>().ok());
        let target_uah = match (state, charge_now, charge_full) {
            (ChargeState::Discharging, Some(now), _) if now > 0 => Some(now),
            (ChargeState::Charging, Some(now), Some(full)) if full > now => Some(full - now),
            _ => None,
        };
        if let Some(uah) = target_uah {
            let secs = (u128::from(uah) * 3600) / u128::from(ua);
            if (1..=604_800).contains(&secs) {
                return Some(secs as u32);
            }
        }
    }
    None
}

#[cfg(any(test, target_os = "linux"))]
fn parse_system_battery_candidate(uevent: &str) -> Option<((bool, bool, bool, bool), BatteryTelemetry)> {
    let kind = uevent_field(uevent, "TYPE")?;
    if !kind.eq_ignore_ascii_case("battery") {
        return None;
    }
    let system_scope = match uevent_field(uevent, "SCOPE") {
        Some(v) if v.eq_ignore_ascii_case("device") => return None,
        Some(v) if v.eq_ignore_ascii_case("system") => true,
        Some(v) if v.eq_ignore_ascii_case("unknown") => false,
        None => false,
        _ => return None,
    };
    match uevent_field(uevent, "PRESENT") {
        Some("0") => return None,
        Some("1") | None => {}
        _ => return None,
    }
    let name = uevent_field(uevent, "NAME").unwrap_or_default();
    let lower_name = name.to_ascii_lowercase();
    if !system_scope {
        let conventional = matches!(lower_name.as_str(), "battery" | "bms" | "main-battery" | "qcom-battery")
            || lower_name
                .strip_prefix("bat")
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
        if !conventional {
            return None;
        }
    }
    let percent = parse_battery_percent(uevent);
    let state = ChargeState::parse(uevent_field(uevent, "STATUS").unwrap_or_default());
    let fault = matches!(
        uevent_field(uevent, "HEALTH").unwrap_or_default().to_ascii_lowercase().as_str(),
        "overheat"
            | "cold"
            | "dead"
            | "over voltage"
            | "over current"
            | "unspecified failure"
            | "watchdog timer expire"
            | "safety timer expire"
    );
    let temp_tenths_c = uevent_field(uevent, "TEMP")
        .and_then(|v| v.parse::<i16>().ok())
        .filter(|v| (-600..=1500).contains(v));
    let power_mw = parse_power_mw(uevent);
    let remaining_secs = if fault {
        None
    } else {
        parse_remaining_secs(uevent, state, power_mw)
    };
    let primary_name = lower_name == "battery" || lower_name == "bat0" || lower_name == "qcom-battery";
    let rank = (system_scope, percent.is_some(), primary_name, state != ChargeState::Unknown);
    Some((
        rank,
        BatteryTelemetry {
            percent,
            state,
            power_mw,
            remaining_secs,
            temp_tenths_c,
            fault,
        },
    ))
}

#[cfg(any(test, target_os = "linux"))]
fn select_system_battery<'a>(samples: impl IntoIterator<Item = &'a str>) -> BatteryTelemetry {
    let mut best: Option<((bool, bool, bool, bool), BatteryTelemetry)> = None;
    for sample in samples {
        let Some((rank, telemetry)) = parse_system_battery_candidate(sample) else {
            continue;
        };
        if best.as_ref().is_none_or(|(old, _)| rank > *old) {
            best = Some((rank, telemetry));
        }
    }
    best.map_or_default(|(_, telemetry)| telemetry)
}

#[cfg(any(test, target_os = "linux"))]
fn classify_thermal_zone(zone_type: &str) -> Option<ThermalDomain> {
    let low = zone_type.trim().to_ascii_lowercase();
    if low.is_empty() {
        return None;
    }
    // Reject non-CPU/GPU sensors explicitly so they never masquerade as package thermals.
    for excluded in [
        "battery", "bms", "pmic", "charger", "chg", "usb", "wifi", "wlan", "modem", "camera", "cam", "skin",
        "xo-therm", "xo_therm", "ddr", "npu", "nsp", "display", "panel", "nvme",
    ] {
        if low.contains(excluded) {
            return None;
        }
    }
    if low.starts_with("gpuss")
        || low.contains("gpu")
        || low.contains("adreno")
        || low.contains("kgsl")
        || low.contains("nouveau")
        || low.contains("panfrost")
        || low.contains("mali")
    {
        return Some(ThermalDomain::Gpu);
    }
    if low.starts_with("cpuss")
        || low.starts_with("cpu")
        || low.starts_with("cluster")
        || low.contains("big-core")
        || low.contains("prime-core")
        || low.contains("soc-thermal")
        || low.contains("soc_thermal")
        || low.contains("ap-thermal")
        || low.contains("x86_pkg_temp")
        || low == "coretemp"
        || low == "k10temp"
        || low == "zenpower"
        || low == "tctl"
    {
        return Some(ThermalDomain::Cpu);
    }
    None
}

#[cfg(any(test, target_os = "linux"))]
fn parse_thermal_millic(raw: &str) -> Option<i16> {
    let mc: i32 = raw.trim().parse().ok()?;
    // Filter kernel sentinel values (e.g. 0, -40000, -273000) and absurd spikes.
    if !(1_000..=150_000).contains(&mc) {
        return None;
    }
    Some(((mc + 50) / 100) as i16)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_thermal_readings<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> ThermalTelemetry {
    let mut cpu: Option<i16> = None;
    let mut gpu: Option<i16> = None;
    for (zone_type, raw_temp) in entries {
        let Some(domain) = classify_thermal_zone(zone_type) else {
            continue;
        };
        let Some(tenths) = parse_thermal_millic(raw_temp) else {
            continue;
        };
        match domain {
            ThermalDomain::Cpu => cpu = Some(cpu.map_or(tenths, |prev| prev.max(tenths))),
            ThermalDomain::Gpu => gpu = Some(gpu.map_or(tenths, |prev| prev.max(tenths))),
        }
    }
    ThermalTelemetry {
        cpu_tenths_c: cpu,
        gpu_tenths_c: gpu,
    }
}

#[cfg(any(test, target_os = "linux"))]
fn short_drm_connector_name(sysfs_name: &str) -> Option<String> {
    // Convert "card1-DP-1" -> "DP-1" while validating printable ASCII.
    let (_, short) = sysfs_name.split_once('-')?;
    if short.is_empty()
        || short.len() > 32
        || !short.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    Some(short.to_owned())
}

#[cfg(any(test, target_os = "linux"))]
fn classify_drm_connectors<'a>(connectors: impl IntoIterator<Item = DrmConnector<'a>>) -> DisplayTopology {
    let mut active_internal = false;
    let mut active_external: Option<String> = None;
    let mut connected_internal = false;
    let mut connected_external: Option<String> = None;

    for conn in connectors {
        if !conn.connected || conn.name.contains("-Writeback-") {
            continue;
        }
        let is_internal = conn.name.contains("-DSI-") || conn.name.contains("-eDP-");
        let is_external = conn.name.contains("-DP-")
            || conn.name.contains("-HDMI-")
            || conn.name.contains("-DVI-")
            || conn.name.contains("-VGA-");
        if !is_internal && !is_external {
            continue;
        }
        let active = conn.enabled.unwrap_or(true);
        if is_internal {
            connected_internal = true;
            active_internal |= active;
        } else {
            let label = short_drm_connector_name(conn.name);
            if connected_external.is_none() {
                connected_external = label.clone();
            }
            if active && active_external.is_none() {
                active_external = label;
            }
        }
    }

    match (active_internal, active_external) {
        (true, Some(_)) => DisplayTopology::Dual { refresh_mhz: None },
        (true, None) => DisplayTopology::Internal { refresh_mhz: None },
        (false, Some(connector)) => DisplayTopology::DockedExternal {
            connector: Some(connector),
            refresh_mhz: None,
        },
        (false, None) => match (connected_internal, connected_external) {
            (true, Some(_)) => DisplayTopology::Dual { refresh_mhz: None },
            (true, None) => DisplayTopology::Internal { refresh_mhz: None },
            (false, Some(connector)) => DisplayTopology::DockedExternal {
                connector: Some(connector),
                refresh_mhz: None,
            },
            (false, None) => DisplayTopology::Unknown,
        },
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn scanout_from_counts(frames: u8, confirmed: u8) -> DirectScanoutStatus {
    if frames == 0 {
        DirectScanoutStatus::NoRecentFrames
    } else if confirmed == 0 {
        DirectScanoutStatus::Composited { frames }
    } else if confirmed >= frames {
        DirectScanoutStatus::Active {
            confirmed: frames,
            frames,
        }
    } else {
        DirectScanoutStatus::Partial { confirmed, frames }
    }
}

/// Merge cached `SystemStatus` battery fallback when sysfs hasn't provided a reading yet.
fn merge_sys_battery(mut battery: BatteryTelemetry, percent: Option<u8>, charging: bool) -> BatteryTelemetry {
    if battery.percent.is_none() && percent.is_some() {
        battery.percent = percent;
        if battery.state == ChargeState::Unknown {
            battery.state = if charging {
                ChargeState::Charging
            } else {
                ChargeState::Discharging
            };
        }
    }
    battery
}

/// Merge Decky tab runtime counts over a local-only scan.
#[cfg(any(test, target_os = "linux"))]
fn merge_decky(base: DeckyPluginsStatus, live: DeckyPluginsStatus) -> DeckyPluginsStatus {
    match live {
        DeckyPluginsStatus::Verified { .. } => live,
        DeckyPluginsStatus::InstalledLocal { .. } if matches!(base, DeckyPluginsStatus::Unavailable) => live,
        _ => base,
    }
}

/// Apply Sway compositor output metadata (topology, refresh rate, HDR flag) onto display telemetry.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn merge_sway_display(
    mut display: DisplayTelemetry,
    internal_active: bool,
    external_active: bool,
    virtual_active: bool,
    active_connector: Option<&str>,
    refresh_mhz: Option<u32>,
    hdr: Option<bool>,
) -> DisplayTelemetry {
    if internal_active && external_active {
        display.topology = DisplayTopology::Dual { refresh_mhz };
    } else if external_active {
        display.topology = DisplayTopology::DockedExternal {
            connector: active_connector.map(str::to_owned),
            refresh_mhz,
        };
    } else if internal_active {
        display.topology = DisplayTopology::Internal { refresh_mhz };
    } else if virtual_active {
        display.topology = DisplayTopology::Virtual;
    }
    if let Some(enabled) = hdr {
        display.hdr = if enabled { HdrStatus::Active } else { HdrStatus::Off };
    }
    display
}

/// Apply DRM connector HDR capability metadata only when compositor HDR status is unknown.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn merge_hdr_capability(mut display: DisplayTelemetry, hdr_metadata_property: bool) -> DisplayTelemetry {
    if display.hdr == HdrStatus::Unknown {
        display.hdr = if hdr_metadata_property {
            HdrStatus::CapableUnknown
        } else {
            HdrStatus::NotDetected
        };
    }
    display
}

// ---- Formatting helpers (pure, localized) ----

pub(super) fn format_watts(power_mw: u32) -> String {
    let tenths = (u64::from(power_mw) + 50) / 100;
    format!("{}.{} W", tenths / 10, tenths % 10)
}

pub(super) fn format_duration_compact(secs: u32) -> String {
    if secs < 60 {
        return t!("< 1m").to_owned();
    }
    let total_mins = (secs + 30) / 60;
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if hours == 0 {
        format!("{mins}m")
    } else if mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {mins:02}m")
    }
}

pub(super) fn format_refresh_hz(refresh_mhz: u32) -> Option<String> {
    if refresh_mhz == 0 {
        return None;
    }
    let formatted = format!("{}.{:03}", refresh_mhz / 1000, refresh_mhz % 1000);
    Some(format!("{} Hz", formatted.trim_end_matches('0').trim_end_matches('.')))
}

pub(super) fn format_temp_tenths(tenths_c: i16) -> String {
    format!("{:.1} °C", f32::from(tenths_c) / 10.0)
}

pub(super) fn format_battery_summary(battery: &BatteryTelemetry) -> String {
    if battery.percent.is_none()
        && battery.state == ChargeState::Unknown
        && battery.power_mw.is_none()
        && !battery.fault
    {
        return t!("Unavailable").to_owned();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(pct) = battery.percent {
        parts.push(format!("{pct}%"));
    }
    let state_label = match battery.state {
        ChargeState::Charging => Some(t!("Charging")),
        ChargeState::Discharging => Some(t!("Discharging")),
        ChargeState::Full => Some(t!("Fully charged")),
        ChargeState::NotCharging => Some(t!("Not charging")),
        ChargeState::Unknown => None,
    };
    if let Some(label) = state_label {
        parts.push(label.to_owned());
    }
    if let Some(mw) = battery.power_mw {
        parts.push(format_watts(mw));
    }
    if battery.fault {
        parts.push(t!("Battery fault").to_owned());
        if let Some(temp) = battery.temp_tenths_c {
            parts.push(format_temp_tenths(temp));
        }
    } else {
        if let Some(secs) = battery.remaining_secs {
            let compact = format_duration_compact(secs);
            let eta = match battery.state {
                ChargeState::Charging => t!("{time} to full", time = compact),
                _ => t!("{time} left", time = compact),
            };
            parts.push(eta);
        }
        if battery.power_mw.is_none()
            && let Some(temp) = battery.temp_tenths_c
        {
            parts.push(format_temp_tenths(temp));
        }
    }
    if parts.is_empty() {
        t!("Unavailable").to_owned()
    } else {
        parts.join(" · ")
    }
}

pub(super) fn format_thermals_summary(thermals: &ThermalTelemetry) -> String {
    match (thermals.cpu_tenths_c, thermals.gpu_tenths_c) {
        (Some(cpu), Some(gpu)) => format!("CPU {} · GPU {}", format_temp_tenths(cpu), format_temp_tenths(gpu)),
        (Some(cpu), None) => format!("CPU {} · GPU —", format_temp_tenths(cpu)),
        (None, Some(gpu)) => format!("CPU — · GPU {}", format_temp_tenths(gpu)),
        (None, None) => t!("Unavailable").to_owned(),
    }
}

pub(super) fn format_display_summary(display: &DisplayTelemetry) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &display.topology {
        DisplayTopology::Internal { refresh_mhz } => {
            parts.push(t!("Internal display").to_owned());
            if let Some(hz) = refresh_mhz.and_then(format_refresh_hz) {
                parts.push(hz);
            }
        }
        DisplayTopology::DockedExternal { connector, refresh_mhz } => {
            let label = match connector.as_deref() {
                Some(name) => t!("Docked ({name})", name = name),
                None => t!("Docked external").to_owned(),
            };
            parts.push(label);
            if let Some(hz) = refresh_mhz.and_then(format_refresh_hz) {
                parts.push(hz);
            }
        }
        DisplayTopology::Dual { refresh_mhz } => {
            parts.push(t!("Internal + External").to_owned());
            if let Some(hz) = refresh_mhz.and_then(format_refresh_hz) {
                parts.push(hz);
            }
        }
        DisplayTopology::Virtual => {
            parts.push(t!("Virtual display").to_owned());
        }
        DisplayTopology::Unknown => {
            parts.push(t!("Unknown").to_owned());
        }
    }
    let hdr_label = match display.hdr {
        HdrStatus::Active => Some(t!("HDR on")),
        HdrStatus::Off => Some(t!("SDR")),
        HdrStatus::CapableUnknown => Some(t!("HDR capable")),
        HdrStatus::NotDetected => Some(t!("No HDR")),
        HdrStatus::Unknown => None,
    };
    if let Some(label) = hdr_label {
        parts.push(label.to_owned());
    }
    parts.join(" · ")
}

pub(super) fn compositor_label(kind: CompositorKind) -> &'static str {
    match kind {
        CompositorKind::SwayVulkan => "Sway Vulkan",
        CompositorKind::SwayGles2 => "Sway GLES2",
        CompositorKind::SwayWayland => "Sway Wayland",
        CompositorKind::KwinWayland => "KWin Wayland",
        CompositorKind::Gamescope => "Gamescope",
        CompositorKind::Hyprland => "Hyprland",
        CompositorKind::Wayland => "Wayland",
        CompositorKind::X11 => "X11",
        CompositorKind::Windows => "Windows",
        CompositorKind::MacOs => "macOS",
        CompositorKind::Unknown => t!("Unknown"),
    }
}

pub(super) fn format_compositor_summary(compositor: CompositorKind, scanout: DirectScanoutStatus) -> String {
    let comp = compositor_label(compositor);
    let scan = match scanout {
        DirectScanoutStatus::Active { confirmed, frames } => {
            t!("Direct scanout ({confirmed}/{frames})", confirmed = confirmed, frames = frames)
        }
        DirectScanoutStatus::Partial { confirmed, frames } => {
            t!("Partial scanout ({confirmed}/{frames})", confirmed = confirmed, frames = frames)
        }
        DirectScanoutStatus::Composited { frames } => {
            t!("Composited (0/{frames})", frames = frames)
        }
        DirectScanoutStatus::Unconfirmed => t!("Scanout unconfirmed").to_owned(),
        DirectScanoutStatus::NoRecentFrames => t!("No recent frames").to_owned(),
        DirectScanoutStatus::Virtual(frames) => t!("Virtual ({frames} frames)", frames = frames),
        DirectScanoutStatus::Unavailable => t!("Scanout unavailable").to_owned(),
    };
    format!("{comp} · {scan}")
}

pub(super) fn format_decky_summary(decky: DeckyPluginsStatus) -> String {
    match decky {
        DeckyPluginsStatus::Verified { active, total } => {
            t!("{active} active · {total} installed", active = active, total = total)
        }
        DeckyPluginsStatus::InstalledLocal { installed } => {
            t!("{n} installed (local)", n = installed)
        }
        DeckyPluginsStatus::Unavailable => t!("Unavailable").to_owned(),
    }
}

// ---- Strictly read-only Linux sysfs collectors ----

#[cfg(target_os = "linux")]
fn sane_sysfs_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 128
        && !name.contains('/')
        && !name.chars().any(char::is_control)
}

#[cfg(target_os = "linux")]
fn read_sysfs_readonly(path: &std::path::Path, max_bytes: usize) -> Option<String> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

#[cfg(target_os = "linux")]
fn collect_linux_battery() -> BatteryTelemetry {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return BatteryTelemetry::default();
    };
    let mut rows = Vec::new();
    for entry in entries.flatten().take(MAX_POWER_SUPPLIES) {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| sane_sysfs_name(n)) else {
            continue;
        };
        let path = entry.path().join("uevent");
        if let Some(content) = read_sysfs_readonly(&path, MAX_SYSFS_BYTES) {
            rows.push(format!("POWER_SUPPLY_NAME={name}\n{content}"));
        }
    }
    select_system_battery(rows.iter().map(String::as_str))
}

#[cfg(target_os = "linux")]
fn collect_linux_thermals() -> ThermalTelemetry {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/thermal") {
        for entry in entries.flatten().take(MAX_THERMAL_ZONES) {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("thermal_zone") {
                continue;
            }
            let dir = entry.path();
            if let (Some(kind), Some(temp)) = (
                read_sysfs_readonly(&dir.join("type"), 128),
                read_sysfs_readonly(&dir.join("temp"), 64),
            ) {
                pairs.push((kind, temp));
            }
        }
    }
    let mut result = parse_thermal_readings(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    if result.cpu_tenths_c.is_some() && result.gpu_tenths_c.is_some() {
        return result;
    }

    // Fallback to hwmon for platforms where CPU/GPU sensors are exposed under hwmon.
    let mut hwmon_pairs: Vec<(String, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") {
        for entry in entries.flatten().take(MAX_HWMON_DEVS) {
            let dir = entry.path();
            let Some(dev_name) = read_sysfs_readonly(&dir.join("name"), 128) else {
                continue;
            };
            let dev_name = dev_name.trim().to_owned();
            for idx in 1..=8 {
                let input = dir.join(format!("temp{idx}_input"));
                let Some(temp) = read_sysfs_readonly(&input, 64) else {
                    continue;
                };
                let label = read_sysfs_readonly(&dir.join(format!("temp{idx}_label")), 128)
                    .map(|l| l.trim().to_owned())
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| dev_name.clone());
                let key = if classify_thermal_zone(&label).is_some() {
                    label
                } else {
                    dev_name.clone()
                };
                hwmon_pairs.push((key, temp));
            }
        }
    }
    let fallback = parse_thermal_readings(hwmon_pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    result.cpu_tenths_c = result.cpu_tenths_c.or(fallback.cpu_tenths_c);
    result.gpu_tenths_c = result.gpu_tenths_c.or(fallback.gpu_tenths_c);
    result
}

#[cfg(target_os = "linux")]
fn collect_linux_drm_topology() -> DisplayTopology {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return DisplayTopology::Unknown;
    };
    let mut raw: Vec<(String, bool, Option<bool>)> = Vec::new();
    for entry in entries.flatten().take(MAX_DRM_CONNECTORS) {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| n.starts_with("card") && n.contains('-')) else {
            continue;
        };
        let dir = entry.path();
        let connected = read_sysfs_readonly(&dir.join("status"), 64)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("connected"));
        if !connected {
            continue;
        }
        let enabled = read_sysfs_readonly(&dir.join("enabled"), 64).and_then(|s| {
            let trimmed = s.trim();
            if trimmed.eq_ignore_ascii_case("enabled") {
                Some(true)
            } else if trimmed.eq_ignore_ascii_case("disabled") {
                Some(false)
            } else {
                None
            }
        });
        raw.push((name.to_owned(), connected, enabled));
    }
    classify_drm_connectors(raw.iter().map(|(name, connected, enabled)| DrmConnector {
        name: name.as_str(),
        connected: *connected,
        enabled: *enabled,
    }))
}

fn collect_snapshot_blocking(isolated: bool) -> TelemetrySnapshot {
    let compositor = detect_compositor_from_env();
    if isolated {
        return TelemetrySnapshot {
            compositor,
            ..Default::default()
        };
    }
    #[cfg(target_os = "linux")]
    {
        TelemetrySnapshot {
            battery: collect_linux_battery(),
            thermals: collect_linux_thermals(),
            display: DisplayTelemetry {
                topology: collect_linux_drm_topology(),
                hdr: HdrStatus::Unknown,
            },
            compositor,
            scanout: DirectScanoutStatus::Unavailable,
            decky: super::decky::scan_local_plugin_count(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        TelemetrySnapshot {
            compositor,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(super) struct LiveContext<'a> {
    #[cfg(target_os = "linux")]
    pub decky: DeckyPluginsStatus,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub sway_summary: Option<&'a crate::odin_sway::feedback::OutputSummary>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub color_report: Option<&'a crate::odin_sway::color::Report>,
    pub _marker: std::marker::PhantomData<&'a ()>,
}

// ---- Lifecycle-managed Panel ----

#[derive(Default)]
pub(super) struct Panel {
    lifecycle: Lifecycle,
    snapshot: Option<TelemetrySnapshot>,
    pending: Option<(oneshot::Receiver<TelemetrySnapshot>, JoinHandle<()>)>,
    last_updated: Option<Instant>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.abort_pending();
    }
}

impl Panel {
    fn abort_pending(&mut self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }

    /// Called when leaving the Performance tab, closing QAM, or losing focus.
    /// Immediately cancels in-flight work so zero overhead remains when closed.
    pub(super) fn leave(&mut self) {
        self.abort_pending();
        self.lifecycle = Lifecycle::Dormant;
    }

    /// Called on session/account/game change to clear cached telemetry.
    pub(super) fn invalidate(&mut self) {
        self.abort_pending();
        self.snapshot = None;
        self.last_updated = None;
        self.lifecycle = Lifecycle::Dormant;
    }

    #[cfg(test)]
    pub(super) fn lifecycle(&self) -> Lifecycle {
        self.lifecycle
    }

    fn should_start_refresh(&self, now: Instant, demo: bool, isolated: bool) -> bool {
        if demo || isolated || self.pending.is_some() {
            return false;
        }
        self.lifecycle == Lifecycle::Dormant
            || self.last_updated.is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_INTERVAL)
    }

    fn next_repaint_delay(&self, now: Instant, demo: bool, isolated: bool, active: bool) -> Option<Duration> {
        if demo || isolated || !active || self.lifecycle != Lifecycle::Ready {
            return None;
        }
        let elapsed = self
            .last_updated
            .map_or(REFRESH_INTERVAL, |t| now.saturating_duration_since(t));
        Some(REFRESH_INTERVAL.saturating_sub(elapsed).max(MIN_REPAINT_DELAY))
    }

    fn poll_pending(&mut self, now: Instant) {
        let Some((rx, _)) = self.pending.as_mut() else {
            return;
        };
        match rx.try_recv() {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.last_updated = Some(now);
                self.pending = None;
                self.lifecycle = Lifecycle::Ready;
            }
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => {
                self.last_updated = Some(now);
                self.pending = None;
                self.lifecycle = Lifecycle::Ready;
            }
        }
    }

    fn start_refresh(&mut self, frame: &Frame<'_>, ctx: egui::Context, isolated: bool) {
        self.abort_pending();
        let (tx, rx) = oneshot::channel();
        let task = frame.app._rt.spawn(async move {
            let snap = tokio::task::spawn_blocking(move || collect_snapshot_blocking(isolated))
                .await
                .unwrap_or_default();
            if tx.send(snap).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
        self.lifecycle = Lifecycle::Refreshing;
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        bp: &BigPicture,
        f: &Frame<'_>,
        live: LiveContext<'_>,
    ) {
        let now = Instant::now();
        let demo = f.app.demo;
        let isolated = std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");

        self.poll_pending(now);
        if demo {
            if self.snapshot.is_none() {
                self.snapshot = Some(TelemetrySnapshot {
                    compositor: detect_compositor_from_env(),
                    ..Default::default()
                });
            }
            self.lifecycle = Lifecycle::Ready;
        } else if rows.active && self.should_start_refresh(now, demo, isolated) {
            self.start_refresh(f, rows.ui.ctx().clone(), isolated);
        }

        let mut view = self.snapshot.clone().unwrap_or_else(|| TelemetrySnapshot {
            compositor: detect_compositor_from_env(),
            ..Default::default()
        });
        view.battery = merge_sys_battery(view.battery, bp.sys_status.battery_percent, bp.sys_status.battery_charging);
        #[cfg(target_os = "linux")]
        {
            view.decky = merge_decky(view.decky, live.decky);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if let Some(summary) = live.sway_summary {
                view.display = merge_sway_display(
                    view.display,
                    summary.internal_active,
                    summary.external_active,
                    summary.virtual_active,
                    summary.active_connector.as_deref(),
                    summary.refresh_mhz,
                    summary.hdr,
                );
                if let Some(sv) = summary.view {
                    view.scanout = match sv {
                        crate::odin_sway::feedback::View::NoFrames => DirectScanoutStatus::NoRecentFrames,
                        crate::odin_sway::feedback::View::Virtual(n) => DirectScanoutStatus::Virtual(n),
                        crate::odin_sway::feedback::View::Incomplete => DirectScanoutStatus::Unconfirmed,
                        crate::odin_sway::feedback::View::Output { frames, confirmed } => {
                            scanout_from_counts(frames, confirmed)
                        }
                    };
                }
            }
            if let Some(report) = live.color_report {
                view.display = merge_hdr_capability(view.display, report.hdr_metadata_property);
            }
        }
        let _ = &live;

        rows.caption(t!("Performance & Display"));

        let battery_text = format_battery_summary(&view.battery);
        let thermal_text = format_thermals_summary(&view.thermals);
        let display_text = format_display_summary(&view.display);
        let compositor_text = format_compositor_summary(view.compositor, view.scanout);
        let decky_text = format_decky_summary(view.decky);

        let battery_warn = view.battery.fault || view.battery.percent.is_some_and(|p| p <= 15);
        status_row(rows, "perf-battery", icons::LIGHTNING, t!("Battery"), &battery_text, battery_warn);
        status_row(rows, "perf-thermals", icons::FIRE, t!("Thermals"), &thermal_text, false);
        status_row(rows, "perf-display", icons::MONITOR, t!("Display mode"), &display_text, false);
        status_row(rows, "perf-compositor", icons::STACK, t!("Compositor"), &compositor_text, false);
        status_row(rows, "perf-decky", icons::PUZZLE, t!("Decky plugins"), &decky_text, false);

        let refresh_badge = if self.lifecycle == Lifecycle::Refreshing {
            t!("Reading telemetry…")
        } else {
            t!("Read only")
        };
        if rows.button(
            qa_id("perf-status-refresh"),
            icons::REFRESH,
            t!("Refresh telemetry"),
            refresh_badge,
            false,
        ) && rows.active
            && !demo
            && self.pending.is_none()
        {
            self.start_refresh(f, rows.ui.ctx().clone(), isolated);
            rows.ui.ctx().request_repaint();
        }
        rows.note(t!("Read-only hardware status. Power and NPU settings are not modified."));
        rows.separator();

        if let Some(delay) = self.next_repaint_delay(now, demo, isolated, rows.active) {
            rows.ui.ctx().request_repaint_after(delay);
        }
    }
}

/// Focusable read-only status row so D-pad Up/Down scrolls every metric cleanly
/// into view on the in-game layer with zero focus traps and zero write actions.
fn status_row(rows: &mut DrawerRows<'_>, key: &str, icon: &str, label: &str, value: &str, alert: bool) {
    let rect = rows.next_rect(66.0);
    let _ = rows.tile(qa_id(key), rect);
    if !rect.intersects(rows.clip) {
        return;
    }
    let s = rows.s;
    let p = rows.ui.painter();
    let icon_color = if alert { rows.theme.danger } else { rows.theme.accent };
    p.text(
        rect.left_center() + vec2(26.0 * s, 0.0),
        Align2::CENTER_CENTER,
        icon,
        w::font(22.0 * s),
        icon_color,
    );
    let x = rect.left() + 54.0 * s;
    let max_w = (rect.right() - x - 16.0 * s).max(40.0);
    paint::line(
        p,
        pos2(x, rect.top() + 11.0 * s),
        Align2::LEFT_TOP,
        label,
        w::font_semibold(15.5 * s),
        rows.theme.text_dim,
        max_w,
    );
    paint::line(
        p,
        pos2(x, rect.bottom() - 11.0 * s),
        Align2::LEFT_BOTTOM,
        value,
        w::font_semibold(18.5 * s),
        if alert { rows.theme.danger } else { rows.theme.text },
        max_w,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_parser_extracts_wattage_remaining_time_and_rejects_peripherals() {
        let gamepad = "\
POWER_SUPPLY_NAME=ps-controller-battery
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=Device
POWER_SUPPLY_PRESENT=1
POWER_SUPPLY_CAPACITY=100
POWER_SUPPLY_STATUS=Discharging";

        let odin = "\
POWER_SUPPLY_NAME=qcom-battery
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=System
POWER_SUPPLY_PRESENT=1
POWER_SUPPLY_CAPACITY=78
POWER_SUPPLY_STATUS=Discharging
POWER_SUPPLY_VOLTAGE_NOW=3900000
POWER_SUPPLY_CURRENT_NOW=-2150000
POWER_SUPPLY_CHARGE_NOW=4300000
POWER_SUPPLY_CHARGE_FULL=5500000
POWER_SUPPLY_TEMP=342";

        let battery = select_system_battery([gamepad, odin]);
        assert_eq!(battery.percent, Some(78));
        assert_eq!(battery.state, ChargeState::Discharging);
        // 3.9V * 2.15A = 8.385 W -> 8385 mW
        assert_eq!(battery.power_mw, Some(8385));
        // 4.3 Ah / 2.15 A = 2h = 7200 s
        assert_eq!(battery.remaining_secs, Some(7200));
        assert_eq!(battery.temp_tenths_c, Some(342));
        assert!(!battery.fault);

        let text = format_battery_summary(&battery);
        assert!(text.contains("78%"), "{text}");
        assert!(text.contains("8.4 W"), "{text}");
        assert!(text.contains("2h"), "{text}");
    }

    #[test]
    fn battery_charging_prefers_power_now_and_suppresses_eta_on_fault() {
        let charging = "\
POWER_SUPPLY_NAME=battery
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=System
POWER_SUPPLY_PRESENT=1
POWER_SUPPLY_CAPACITY=42
POWER_SUPPLY_STATUS=Charging
POWER_SUPPLY_POWER_NOW=18240000
POWER_SUPPLY_TIME_TO_FULL_AVG=2880";
        let ok = select_system_battery([charging]);
        assert_eq!(ok.power_mw, Some(18240));
        assert_eq!(ok.remaining_secs, Some(2880));
        let text = format_battery_summary(&ok);
        assert!(text.contains("42%"), "{text}");
        assert!(text.contains("18.2 W"), "{text}");
        assert!(text.contains("48m"), "{text}");

        let faulted = format!("{charging}\nPOWER_SUPPLY_HEALTH=Overheat");
        let bad = select_system_battery([faulted.as_str()]);
        assert!(bad.fault);
        assert_eq!(bad.remaining_secs, None);
        let text = format_battery_summary(&bad);
        assert!(text.contains(t!("Battery fault")), "{text}");
        assert!(!text.contains("48m"), "{text}");
    }

    #[test]
    fn thermal_parser_tracks_cpu_and_gpu_hotspots_and_filters_sentinels() {
        let readings = [
            ("cpuss-0", "51200"),
            ("cpuss-1", "54260"),
            ("gpuss-0", "49000"),
            ("gpuss-1", "0"),
            ("gpu-thermal", "-273000"),
            ("battery", "38000"),
            ("skin-msm-therm", "41000"),
            ("nsp-0", "68000"),
        ];
        let thermals = parse_thermal_readings(readings);
        assert_eq!(thermals.cpu_tenths_c, Some(543));
        assert_eq!(thermals.gpu_tenths_c, Some(490));
        assert_eq!(format_thermals_summary(&thermals), "CPU 54.3 °C · GPU 49.0 °C");

        let cpu_only = ThermalTelemetry { cpu_tenths_c: Some(610), gpu_tenths_c: None };
        assert_eq!(format_thermals_summary(&cpu_only), "CPU 61.0 °C · GPU —");
        assert_eq!(format_thermals_summary(&ThermalTelemetry::default()), t!("Unavailable"));
    }

    #[test]
    fn drm_and_sway_display_mode_and_hdr_formatting() {
        let internal_only = classify_drm_connectors([
            DrmConnector { name: "card1-DSI-1", connected: true, enabled: Some(true) },
            DrmConnector { name: "card1-DP-1", connected: false, enabled: Some(false) },
            DrmConnector { name: "card1-Writeback-1", connected: true, enabled: Some(true) },
        ]);
        assert_eq!(internal_only, DisplayTopology::Internal { refresh_mhz: None });

        let docked = classify_drm_connectors([
            DrmConnector { name: "card1-DSI-1", connected: true, enabled: Some(false) },
            DrmConnector { name: "card1-DP-1", connected: true, enabled: Some(true) },
        ]);
        assert_eq!(
            docked,
            DisplayTopology::DockedExternal {
                connector: Some("DP-1".into()),
                refresh_mhz: None,
            }
        );

        let sway_internal = merge_sway_display(
            DisplayTelemetry::default(),
            true,
            false,
            false,
            Some("DSI-1"),
            Some(120_000),
            None,
        );
        let sway_internal = merge_hdr_capability(sway_internal, true);
        let text = format_display_summary(&sway_internal);
        assert!(text.contains(t!("Internal display")), "{text}");
        assert!(text.contains("120 Hz"), "{text}");
        assert!(text.contains(t!("HDR capable")), "{text}");

        let sway_docked = merge_sway_display(
            DisplayTelemetry::default(),
            false,
            true,
            false,
            Some("HDMI-A-1"),
            Some(59_940),
            Some(true),
        );
        let text = format_display_summary(&sway_docked);
        assert!(text.contains("HDMI-A-1"), "{text}");
        assert!(text.contains("59.94 Hz"), "{text}");
        assert!(text.contains(t!("HDR on")), "{text}");
    }

    #[test]
    fn compositor_and_scanout_classification_covers_sway_vulkan_and_kwin_wayland() {
        let sway_vk = detect_compositor(&CompositorEnv {
            xdg_current_desktop: Some("sway"),
            wayland_display: Some("wayland-1"),
            aurora_sway_pid: Some("1234"),
            aurora_sway_renderer: Some("vulkan"),
            ..Default::default()
        });
        assert_eq!(sway_vk, CompositorKind::SwayVulkan);
        assert_eq!(scanout_from_counts(120, 120), DirectScanoutStatus::Active { confirmed: 120, frames: 120 });
        assert_eq!(scanout_from_counts(120, 90), DirectScanoutStatus::Partial { confirmed: 90, frames: 120 });
        assert_eq!(scanout_from_counts(120, 0), DirectScanoutStatus::Composited { frames: 120 });
        assert_eq!(scanout_from_counts(0, 0), DirectScanoutStatus::NoRecentFrames);
        let line = format_compositor_summary(sway_vk, scanout_from_counts(120, 120));
        assert!(line.contains("Sway Vulkan"), "{line}");
        assert!(line.contains("120/120"), "{line}");

        let kwin = detect_compositor(&CompositorEnv {
            xdg_current_desktop: Some("KDE"),
            wayland_display: Some("wayland-0"),
            ..Default::default()
        });
        assert_eq!(kwin, CompositorKind::KwinWayland);
        let line = format_compositor_summary(kwin, DirectScanoutStatus::Unavailable);
        assert!(line.contains("KWin Wayland"), "{line}");
    }

    #[test]
    fn decky_count_prefers_verified_runtime_over_local_scan() {
        let local = DeckyPluginsStatus::InstalledLocal { installed: 5 };
        let verified = DeckyPluginsStatus::Verified { active: 3, total: 5 };
        assert_eq!(merge_decky(local, DeckyPluginsStatus::Unavailable), local);
        assert_eq!(merge_decky(local, verified), verified);
        assert_eq!(merge_decky(DeckyPluginsStatus::Unavailable, local), local);
        let text = format_decky_summary(verified);
        assert!(text.contains('3') && text.contains('5'), "{text}");
    }

    #[test]
    fn panel_lifecycle_stays_dormant_when_closed_and_throttles_when_open() {
        let now = Instant::now();
        let mut panel = Panel::default();
        assert_eq!(panel.lifecycle(), Lifecycle::Dormant);
        // Dormant panel schedules zero repaints and refreshes once entered.
        assert_eq!(panel.next_repaint_delay(now, false, false, true), None);
        assert!(panel.should_start_refresh(now, false, false));
        // Demo and isolated modes never spawn background refreshes or repaint timers.
        assert!(!panel.should_start_refresh(now, true, false));
        assert!(!panel.should_start_refresh(now, false, true));

        // Transition to Ready with a completed snapshot.
        panel.snapshot = Some(TelemetrySnapshot::default());
        panel.last_updated = Some(now);
        panel.lifecycle = Lifecycle::Ready;
        assert!(!panel.should_start_refresh(now + Duration::from_secs(1), false, false));
        let delay = panel.next_repaint_delay(now + Duration::from_secs(1), false, false, true);
        assert!(delay.is_some_and(|d| d >= Duration::from_secs(1) && d <= REFRESH_INTERVAL));
        // Unfocused drawer does not schedule background repaints.
        assert_eq!(panel.next_repaint_delay(now + Duration::from_secs(1), false, false, false), None);
        // Once TTL elapses, next visible frame triggers a refresh.
        assert!(panel.should_start_refresh(now + REFRESH_INTERVAL, false, false));

        // Leaving the tab or closing QAM returns to Dormant with zero scheduled repaints.
        panel.leave();
        assert_eq!(panel.lifecycle(), Lifecycle::Dormant);
        assert_eq!(panel.next_repaint_delay(now + Duration::from_secs(1), false, false, true), None);
        assert!(panel.snapshot.is_some());

        // Invalidation clears cached telemetry completely.
        panel.invalidate();
        assert_eq!(panel.lifecycle(), Lifecycle::Dormant);
        assert!(panel.snapshot.is_none());
        assert!(panel.last_updated.is_none());
    }

    #[test]
    fn compact_duration_and_refresh_formatters_handle_edge_cases() {
        assert_eq!(format_duration_compact(1), t!("< 1m"));
        assert_eq!(format_duration_compact(59), t!("< 1m"));
        assert_eq!(format_duration_compact(60), "1m");
        assert_eq!(format_duration_compact(3570), "1h");
        assert_eq!(format_duration_compact(3600), "1h");
        assert_eq!(format_duration_compact(4500), "1h 15m");
        assert_eq!(format_watts(50), "0.1 W");
        assert_eq!(format_watts(8385), "8.4 W");
        assert_eq!(format_watts(15000), "15.0 W");
        assert_eq!(format_refresh_hz(0), None);
        assert_eq!(format_refresh_hz(120_000).as_deref(), Some("120 Hz"));
        assert_eq!(format_refresh_hz(59_940).as_deref(), Some("59.94 Hz"));
    }
}
