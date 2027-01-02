//! Strictly read-only Quick Access "Performance & Display" telemetry status panel.
//!
//! Displays live host telemetry when the Performance tab is visible:
//! - Battery %, charge state, estimated wattage and remaining time
//! - CPU and GPU temperatures
//! - Display mode (120Hz internal panel vs docked external) and HDR status
//! - Compositor and direct-scanout status (Sway Vulkan / KWin Wayland / etc.)
//! - Read-only LSFG-VK / frame-generation status and direct-scanout guard
//! - Active / installed Decky plugins count
//!
//! Zero sysfs/hardware/NPU power writes (`Odin3 NPU Power 0.1.1` stays 100% read-only).
//! Zero polling, background work, or repaints when Quick Access is closed or another
//! tab is active, preserving full game direct scanout.

#[cfg(test)]
use super::super::perf_hud_layout::PerfHudSnapshot;
use super::super::perf_hud_layout::{HudLocale, PackReadout, PerfOverlayLevel};
use super::super::Playback;
use super::super::steam_skin_panels::SteamSkinPalette;
use super::framegen_status::{
    FrameGenSnapshot, detect_framegen_live, format_framegen_summary, layer_readouts, observed_framegen,
    PipelinePreferenceScope, current_pipeline_preference, TimingSample,
    format_inventory, format_scanout_hint, framegen_request_row_label, framegen_row_label,
};
use super::{BigPicture, DrawerRows, Frame, paint, qa_button, qa_caption, qa_id, qa_tile};
use egui::{Align2, pos2, vec2};
use i18n::t;
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, task::JoinHandle};
use ui::{icons, widgets as w};

const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const STATUS_MAX_AGE: Duration = Duration::from_secs(5);
const MIN_REPAINT_DELAY: Duration = Duration::from_millis(100);
#[cfg(target_os = "linux")]
const MAX_SYSFS_BYTES: usize = 8 * 1024;
#[cfg(target_os = "linux")]
const MAX_POWER_SUPPLIES: usize = 32;
#[cfg(any(test, target_os = "linux"))]
const MAX_THERMAL_ZONES: usize = 128;
#[cfg(any(test, target_os = "linux"))]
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
            "not charging" | "stopped" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BatteryTelemetry {
    pub percent: Option<u8>,
    pub state: ChargeState,
    /// Instantaneous power at the battery terminals, not charger or whole-system input.
    pub power_mw: Option<u32>,
    /// Metered online external input, never added to battery-terminal power.
    pub ac_input_mw: Option<u32>,
    /// Directional time estimate in seconds (to empty when discharging, to full when charging).
    pub remaining_secs: Option<u32>,
    /// Battery pack temperature in tenths of °C (e.g. 342 = 34.2 °C).
    pub temp_tenths_c: Option<i16>,
    pub fault: bool,
    /// Explicit readback only: charging state by itself does not measure an external supply.
    pub ac: Option<bool>,
    pub low: bool,
}

impl BatteryTelemetry {
    fn pack_readout(&self) -> PackReadout {
        let charging = match self.state {
            ChargeState::Charging => Some(true),
            ChargeState::Discharging => Some(false),
            _ => None,
        };
        PackReadout::new(self.power_mw.filter(|_| !self.fault), self.temp_tenths_c, charging, None)
            .with_ac_input(self.ac_input_mw.filter(|_| !self.fault), matches!(self.state, ChargeState::Full | ChargeState::NotCharging))
    }

    fn detail_readout(&self) -> PackReadout {
        let mut pack = self.pack_readout();
        if self.power_mw.is_some_and(|mw| mw >= 50) {
            // QAM describes the battery; prefer a meaningful terminal measurement.
            pack.system_power_watts = None;
        }
        pack
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FullBatterySource {
    Snapshot(Instant),
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    NativeSystem(Instant, u64),
}

/// The hardware exports a worker ticket, not a stable physical pack ID.
/// Re-reading one fresh ticket is continuous; a new ticket, even Full,
/// requires a new gesture. Never substitute a different pack into an old child.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_full_sample(source: FullBatterySource, read: Option<(FullBatterySource, BatteryTelemetry)>)
    -> Option<BatteryTelemetry>
{
    read.filter(|(ticket, _)| *ticket == source).map(|(_, battery)| battery)
}

#[derive(Clone, Copy, PartialEq)]
struct FullBatteryHitKey {
    source: FullBatterySource,
    viewport: egui::ViewportId,
    rect: egui::Rect,
}

#[derive(Default)]
struct FullBatteryHit {
    shown: Option<(FullBatteryHitKey, u64)>,
    touch_armed: bool,
}

impl FullBatteryHit {
    fn admit(&mut self, key: Option<FullBatteryHitKey>, frame: u64, fresh_down: bool,
        held: bool, pointer_click: bool, activated: bool,
    ) -> bool {
        let Some(key) = key else {
            *self = Self::default();
            return false;
        };
        let current = self.shown.is_some_and(|(old, previous)| old == key
            && frame.checked_sub(previous) == Some(1));
        if !current { self.touch_armed = false; }
        if fresh_down { self.touch_armed = current; }
        let allow = current && activated && (!pointer_click || self.touch_armed);
        if pointer_click || !held { self.touch_armed = false; }
        self.shown = Some((key, frame));
        allow
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_qam_system_battery() -> Option<(Option<(FullBatterySource, BatteryTelemetry)>, Duration)> {
    use super::super::system::SystemStatus;
    let (_, pack, remaining) = SystemStatus::latest_ui_battery_readback()?;
    let battery = pack.map(|pack| (FullBatterySource::NativeSystem(pack.ticket.0, pack.ticket.1), BatteryTelemetry {
        percent: pack.percent,
        state: match (pack.full, pack.stopped, pack.direction) {
            (true, _, _) => ChargeState::Full,
            (_, true, _) => ChargeState::NotCharging,
            (_, _, Some(true)) => ChargeState::Charging,
            (_, _, Some(false)) => ChargeState::Discharging,
            _ => ChargeState::Unknown,
        },
        power_mw: pack.power_mw,
        ac_input_mw: pack.ac_input_mw,
        remaining_secs: pack.seconds,
        temp_tenths_c: pack.temp_tenths_c,
        fault: pack.fault,
        ac: pack.ac,
        low: pack.low,
    }));
    Some((battery, remaining))
}

/// Use a complete accepted pack or a display-only percentage. In particular,
/// an accepted absence/unknown result must not revive a previous pack.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn compatibility_qam_battery(
    accepted: Option<Option<BatteryTelemetry>>,
    percent: Option<u8>,
) -> BatteryTelemetry {
    accepted.map_or_else(
        || BatteryTelemetry { percent, ..Default::default() },
        |pack| pack.unwrap_or_default(),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ThermalTelemetry {
    /// CPU package / hot-spot temperature in tenths of °C.
    pub cpu_tenths_c: Option<i16>,
    /// GPU temperature in tenths of °C.
    pub gpu_tenths_c: Option<i16>,
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DirectScanoutStatus {
    #[default]
    Unavailable,
    NoRecentFrames,
    /// Headless or virtual display session (no physical DRM panel).
    VirtualOutput,
    Virtual(u8),
    Unconfirmed,
    /// Live DRM plane read confirms GPU composition (e.g. portrait compositor FB).
    GpuComposite { buffer: [u32; 2] },
    /// Live DRM plane read confirms hardware direct scanout (e.g. rotated landscape FB on DPU).
    HardwareDirect {
        rotation_mask: u64,
        buffer: [u32; 2],
        destination: [u32; 2],
    },
    Composited { frames: u8 },
    Partial { confirmed: u8, frames: u8 },
    Active { confirmed: u8, frames: u8 },
}

impl DirectScanoutStatus {
    /// Returns `true` only when live DRM or presentation feedback confirms
    /// hardware direct scanout on a physical display. Virtual outputs and
    /// missing/unconfirmed feedback always return `false`.
    pub(super) fn is_hardware_direct(self) -> bool {
        self.observed_panel_direct() == Some(true)
    }

    /// Deliberately independent of layer/config/refresh data. Mixed,
    /// virtual or missing feedback cannot establish a boolean panel state.
    fn observed_panel_direct(self) -> Option<bool> {
        match self {
            Self::HardwareDirect { .. } => Some(true),
            Self::Active { frames, confirmed } if frames > 0 && frames == confirmed => Some(true),
            Self::GpuComposite { .. } => Some(false),
            Self::Composited { frames } if frames > 0 => Some(false),
            _ => None,
        }
    }

    pub(super) fn is_virtual(self) -> bool {
        matches!(self, Self::VirtualOutput | Self::Virtual(_))
    }

    #[cfg(test)]
    pub(super) fn is_missing_feedback(self) -> bool {
        matches!(self, Self::Unavailable | Self::Unconfirmed | Self::NoRecentFrames)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DeckyPluginsStatus {
    #[default]
    Unavailable,
    /// Verified against Decky Loader runtime via the Decky tab snapshot.
    Verified { active: usize, total: usize },
    /// Read-only local manifest count only (Decky Loader frontend slot untouched).
    InstalledLocal { installed: usize },
}

// The source is Armada's service readback, never the selected settings row or
// an inference from the game's mere presence. Keep an actual before/override/
// after sequence to distinguish a return to baseline from first observing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadbackTier { Eco, Balanced, Performance }

impl ReadbackTier {
    fn parse(s: Option<&str>) -> Option<Self> {
        match s?.trim().to_ascii_lowercase().as_str() {
            "eco" => Some(Self::Eco), "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance), _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self { Self::Eco => t!("Eco"), Self::Balanced => t!("Balanced"), Self::Performance => t!("Performance") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileSource { Global, Override, Restored }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileReturn {
    Waiting { after: std::time::SystemTime, deadline: Instant },
    Unconfirmed { after: std::time::SystemTime },
}

impl ProfileReturn {
    fn after(self) -> std::time::SystemTime {
        match self {
            Self::Waiting { after, .. } | Self::Unconfirmed { after } => after,
        }
    }

    fn at(self, now: Instant) -> Self {
        match self {
            Self::Waiting { after, deadline } if now >= deadline => Self::Unconfirmed { after },
            _ => self,
        }
    }

    fn caption(self) -> &'static str {
        match self {
            Self::Waiting { .. } => t!("Waiting for a runtime receipt"),
            Self::Unconfirmed { .. } => t!("Hardware did not confirm the requested performance settings."),
        }
    }
}

#[derive(Default)]
struct ProfileReadback {
    baseline: Option<client::armada_session::ArmadaPerfState>,
    distinct_override: bool,
    restored: bool,
    last_idle_sample: Option<std::time::SystemTime>,
    last_override_write: Option<std::time::SystemTime>,
    last_sample: Option<(std::time::SystemTime, client::armada_session::ArmadaPerfState)>,
    returning: Option<ProfileReturn>,
}

impl ProfileReadback {
    fn begin_return(&mut self, now: Instant) {
        self.returning = self.last_override_write.take()
            .filter(|_| self.distinct_override)
            .map(|after| ProfileReturn::Waiting { after, deadline: now + STATUS_MAX_AGE });
    }

    fn accept(
        &mut self,
        game: Option<model::AppId>,
        sample: Option<&(std::time::SystemTime, client::armada_session::ArmadaPerfState)>,
        started: std::time::SystemTime,
        now: Instant,
        wall: std::time::SystemTime,
    ) -> Option<(ProfileSource, ReadbackTier)> {
        self.returning = self.returning.map(|phase| phase.at(now));
        let (when, state) = sample?;
        if *when > wall || self.last_sample.as_ref().is_some_and(|(last, prior)|
            *when < *last || (*when == *last && state != prior)) {
            return None;
        }
        if let Some(phase) = self.returning {
            // The pre-game baseline file can be reread after exit. Require a
            // strictly newer daemon write than the matching override, and do
            // not adopt another game's override or an unrelated global value.
            if game.is_some() || *when <= phase.after() {
                return None;
            }
            if state.effective_override().is_some() {
                // Seeing a later active override also fences a rolled-back
                // file; keep waiting for a still newer baseline.
                self.last_sample = Some((*when, state.clone()));
                return None;
            }
            if state.active == Some(true) || self.baseline.as_ref() != state.global.as_deref() {
                self.last_sample = Some((*when, state.clone()));
                self.returning = Some(ProfileReturn::Unconfirmed { after: *when });
                return None;
            }
            let projection = self.observe(game, state)?;
            self.returning = None;
            self.last_sample = Some((*when, state.clone()));
            self.last_idle_sample = Some(wall);
            return Some(projection);
        }
        if game.is_some() {
            // An unlabeled global sample can be a delayed launcher update.
            // Only a new, explicitly matching override can prove this game.
            let floor = self.last_idle_sample.map_or(started, |idle| idle.max(started));
            if *when <= floor {
                return None;
            }
            if state.effective_override().is_none() {
                // A strictly newer daemon write after an active override means
                // the override was withdrawn in-game (e.g. switched back to Global).
                // Advance the watermark so pre-withdrawal override files cannot replay.
                if self.last_override_write.is_some_and(|at| *when > at) {
                    self.last_sample = Some((*when, state.clone()));
                }
                return None;
            }
        }
        // This readback is newer, even if it cannot confirm the active game.
        // Do not let an older override resurrect after an inconclusive sample.
        self.last_sample = Some((*when, state.clone()));
        let projection = self.observe(game, state)?;
        if projection.0 == ProfileSource::Override {
            self.last_override_write = Some(*when);
        } else if game.is_none() {
            self.last_idle_sample = Some(wall);
        }
        Some(projection)
    }

    fn observe(&mut self, game: Option<model::AppId>, state: &client::armada_session::ArmadaPerfState)
        -> Option<(ProfileSource, ReadbackTier)> {
        let global = state.global.as_deref().filter(|g| g.appid.is_none() && g.pid.is_none()
            && g.active != Some(true) && g.override_state.is_none() && g.global.is_none());
        if let Some(active) = state.effective_override() {
            let id = active.appid.as_deref()?.parse::<model::AppId>().ok().filter(|v| *v != 0)?;
            if game != Some(id) || active.active == Some(false) || state.active == Some(false)
                || state.appid.as_deref().is_some_and(|v| v.parse().ok() != Some(id))
                || (active.active != Some(true) && active.pid.is_none())
                || active.pid.is_some_and(|v| v <= 1)
                || state.pid.zip(active.pid).is_some_and(|(top, nested)| top != nested) {
                return None;
            }
            let tier = ReadbackTier::parse(active.power_profile.as_deref())?;
            self.restored = false;
            // Do not invent the prior baseline from the override's nested global.
            self.distinct_override = self.baseline.as_ref().is_some_and(|before|
                global == Some(before) && ReadbackTier::parse(before.power_profile.as_deref()).is_some_and(|v| v != tier));
            return Some((ProfileSource::Override, tier));
        }
        if state.active == Some(true) { return None; }
        let global = global?;
        let tier = ReadbackTier::parse(global.power_profile.as_deref())?;
        if game.is_none() {
            self.restored = (self.restored || self.distinct_override) && self.baseline.as_ref() == Some(global);
            self.distinct_override = false;
            self.baseline = Some(global.clone());
        } else {
            self.restored = false;
            self.distinct_override = false;
        }
        Some((if self.restored { ProfileSource::Restored } else { ProfileSource::Global }, tier))
    }
}

#[cfg(target_os = "linux")]
fn read_armada_sample() -> Option<(std::time::SystemTime, client::armada_session::ArmadaPerfState)> {
    use std::{fs::OpenOptions, io::Read, os::fd::AsRawFd, os::unix::fs::{MetadataExt, OpenOptionsExt}};
    // Read only the known daemon directory and one bounded regular file, on the
    // existing background refresh. A missing/untrusted service yields no sample.
    let dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/run/armada").ok()?;
    let dm = dir.metadata().ok()?;
    if dm.uid() != 0 || dm.mode() & 0o022 != 0 { return None; }
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(format!("/proc/self/fd/{}/perf-state.json", dir.as_raw_fd())).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.uid() != 0 || before.mode() & 0o022 != 0 || before.len() > 131072 { return None; }
    let when = before.modified().ok()?;
    let mut raw = String::new();
    (&file).take(131073).read_to_string(&mut raw).ok()?;
    let after = file.metadata().ok()?;
    if raw.len() as u64 != before.len() || after.len() != before.len() || after.modified().ok()? != when
        || when > std::time::SystemTime::now() { return None; }
    Some((when, client::armada_session::parse_perf_state_str(&raw).ok()?))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TelemetrySnapshot {
    pub battery: BatteryTelemetry,
    pub thermals: ThermalTelemetry,
    // The actual start of this thermal collection, never receiver delivery time.
    thermal_observed_at: Option<Instant>,
    pub display: DisplayTelemetry,
    pub compositor: CompositorKind,
    pub scanout: DirectScanoutStatus,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    plane_observed_at: Option<Instant>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    plane_layer: Option<super::framegen_status::QamPlaneLayer>,
    pub framegen: FrameGenSnapshot,
    // Only the bounded mode and sanitizer warning, never arbitrary debug text.
    #[cfg(target_os = "linux")]
    turnip_config: Option<(Option<client::odin_turnip::Mode>, bool)>,
    armada: Option<(std::time::SystemTime, client::armada_session::ArmadaPerfState)>,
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

    if non_empty(env.gamescope_display).is_some() {
        return CompositorKind::Gamescope;
    }

    if non_empty(env.swaysock).is_some() || non_empty(env.aurora_sway_pid).is_some() {
        let renderer = non_empty(env.aurora_sway_renderer).or_else(|| non_empty(env.wlr_renderer));
        return match renderer.map(str::to_ascii_lowercase).as_deref() {
            Some("vulkan") => CompositorKind::SwayVulkan,
            Some("gles2") => CompositorKind::SwayGles2,
            _ => CompositorKind::SwayWayland,
        };
    }

    if desktop_has("gamescope") {
        return CompositorKind::Gamescope;
    }

    if desktop_has("sway") {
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

#[derive(Clone, Copy, Debug, Default)]
struct VirtualOutputEnv<'a> {
    wlr_backends: Option<&'a str>,
    wayland_display: Option<&'a str>,
    kwin_wayland_no_drm: Option<&'a str>,
    qt_qpa_platform: Option<&'a str>,
    aurora_virtual_output: Option<&'a str>,
}

fn is_env_truthy(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
            || v.eq_ignore_ascii_case("on")
    })
}

/// Detect headless, nested Wayland/X11, or KWin virtual output sessions from
/// environment markers so they are never misreported as hardware direct scanout.
fn detect_virtual_output_env(env: &VirtualOutputEnv<'_>) -> bool {
    if is_env_truthy(env.aurora_virtual_output) || is_env_truthy(env.kwin_wayland_no_drm) {
        return true;
    }
    if let Some(backends) = env.wlr_backends {
        for token in backends.split(',').map(str::trim) {
            if token.eq_ignore_ascii_case("headless")
                || token.eq_ignore_ascii_case("wayland")
                || token.eq_ignore_ascii_case("x11")
            {
                return true;
            }
        }
    }
    if let Some(platform) = env.qt_qpa_platform.map(str::trim) {
        if platform.eq_ignore_ascii_case("offscreen") || platform.eq_ignore_ascii_case("minimal") {
            return true;
        }
    }
    if let Some(display) = env.wayland_display.map(str::trim) {
        let low = display.to_ascii_lowercase();
        if low.contains("headless") || low.contains("virtual") {
            return true;
        }
    }
    false
}

fn detect_virtual_output_from_env() -> bool {
    let get = |key: &str| std::env::var(key).ok();
    let wlr_backends = get("WLR_BACKENDS");
    let wayland_display = get("WAYLAND_DISPLAY");
    let kwin_wayland_no_drm = get("KWIN_WAYLAND_NO_DRM");
    let qt_qpa_platform = get("QT_QPA_PLATFORM");
    let aurora_virtual_output = get("AURORA_VIRTUAL_OUTPUT");
    detect_virtual_output_env(&VirtualOutputEnv {
        wlr_backends: wlr_backends.as_deref(),
        wayland_display: wayland_display.as_deref(),
        kwin_wayland_no_drm: kwin_wayland_no_drm.as_deref(),
        qt_qpa_platform: qt_qpa_platform.as_deref(),
        aurora_virtual_output: aurora_virtual_output.as_deref(),
    })
}

#[cfg(any(test, target_os = "linux"))]
fn is_virtual_connector_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    low.starts_with("headless")
        || low.starts_with("virtual")
        || low.starts_with("wl-")
        || low.starts_with("x11-")
        || low.contains("kwin-virtual")
        || low.contains("-virtual-")
        || low.contains("-headless-")
        || low.contains("-wl-")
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
    let raw_uv = uevent_field(uevent, "VOLTAGE_NOW")
        .and_then(|v| v.parse::<i64>().ok())
        .map(i64::unsigned_abs);
    let nonzero_ua = ["CURRENT_NOW", "CURRENT_AVG"].into_iter().find_map(|key| {
        uevent_field(uevent, key)?
            .parse::<i64>()
            .ok()
            .map(i64::unsigned_abs)
            .filter(|&ua| ua > 0)
    });
    let saw_zero_ua = ["CURRENT_NOW", "CURRENT_AVG"].into_iter().any(|key| {
        uevent_field(uevent, key)
            .and_then(|v| v.parse::<i64>().ok())
            .is_some_and(|ua| ua == 0)
    });
    let vi_mw_raw = match (raw_uv, nonzero_ua) {
        (Some(uv), Some(ua)) if uv > 0 => Some((u128::from(uv) * u128::from(ua)) / 1_000_000_000),
        _ => None,
    };
    let vi_mw = vi_mw_raw.and_then(|mw| (50..=150_000).contains(&mw).then_some(mw as u32));
    let is_idle_current = vi_mw_raw.is_some_and(|mw| mw < 50)
        || (nonzero_ua.is_none()
            && (saw_zero_ua
                || uevent_field(uevent, "STATUS")
                    .is_some_and(|s| s.eq_ignore_ascii_case("Full"))));

    for key in ["POWER_NOW", "POWER_AVG"] {
        if let Some(uw) = uevent_field(uevent, key).and_then(|v| v.parse::<i64>().ok()) {
            let mw = uw.unsigned_abs() / 1000;
            if (50..=150_000).contains(&mw) {
                let mw = mw as u32;
                // Guard against qcom-battmgr bogus ~65-72 W readings while V*I is ~1 W or battery is Full/0 A.
                if let Some(real_vi) = vi_mw
                    && mw > 20_000
                    && mw > real_vi.saturating_mul(4)
                {
                    return Some(real_vi);
                }
                if is_idle_current && mw > 20_000 {
                    return vi_mw;
                }
                return Some(mw);
            }
        }
    }
    vi_mw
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
    let power_uw = ["POWER_NOW", "POWER_AVG"].into_iter().find_map(|key| {
        uevent_field(uevent, key)?
            .parse::<i64>()
            .ok()
            .map(i64::unsigned_abs)
            .filter(|&uw| uw >= 100_000)
    });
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

    let current_ua = ["CURRENT_NOW", "CURRENT_AVG"].into_iter().find_map(|key| {
        uevent_field(uevent, key)?
            .parse::<i64>()
            .ok()
            .map(i64::unsigned_abs)
            .filter(|&ua| ua >= 20_000)
    });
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
        let conventional = matches!(lower_name.as_str(), "battery" | "bms" | "main-battery" | "qcom-battery" | "qcom-battmgr-bat")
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
            | "hot"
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
    // Averages remain valid for ETA estimation, never for the instantaneous readout.
    let power_mw = super::super::perf_hud_layout::instant_supply_mw(|key| uevent_field(uevent, key));
    let remaining_secs = if fault {
        None
    } else {
        parse_remaining_secs(uevent, state, parse_power_mw(uevent))
    };
    let primary_name = lower_name == "battery" || lower_name == "bat0" || lower_name == "qcom-battery";
    let rank = (system_scope, percent.is_some(), primary_name, state != ChargeState::Unknown);
    Some((
        rank,
        BatteryTelemetry {
            percent,
            state,
            power_mw,
            ac_input_mw: None,
            remaining_secs,
            temp_tenths_c,
            fault,
            ..Default::default()
        },
    ))
}

#[cfg(any(test, target_os = "linux"))]
fn select_system_battery<'a>(samples: impl IntoIterator<Item = &'a str>) -> BatteryTelemetry {
    let mut best: Option<((bool, bool, bool, bool), BatteryTelemetry)> = None;
    let mut external = super::super::perf_hud_layout::ExternalInput::default();
    for sample in samples {
        external.observe(|key| uevent_field(sample, key));
        let Some((rank, telemetry)) = parse_system_battery_candidate(sample) else {
            continue;
        };
        if best.as_ref().is_none_or(|(old, _)| rank > *old) {
            best = Some((rank, telemetry));
        }
    }
    best.map_or_default(|(_, mut telemetry)| {
        telemetry.ac_input_mw = external.mw();
        telemetry
    })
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

#[cfg(test)]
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
    let mut list: Vec<DrmConnector<'a>> = connectors.into_iter().collect();
    // sysfs read_dir order is arbitrary; sort so connector selection is deterministic.
    list.sort_by(|a, b| a.name.cmp(b.name));

    let mut active_internal = false;
    let mut active_external = false;
    let mut active_external_label: Option<String> = None;
    let mut connected_internal = false;
    let mut connected_external = false;
    let mut connected_external_label: Option<String> = None;
    let mut connected_virtual = false;

    for conn in list {
        if !conn.connected || conn.name.contains("-Writeback-") {
            continue;
        }
        let is_internal = conn.name.contains("-DSI-") || conn.name.contains("-eDP-");
        let is_external = conn.name.contains("-DP-")
            || conn.name.contains("-HDMI-")
            || conn.name.contains("-DVI-")
            || conn.name.contains("-VGA-");
        if !is_internal && !is_external {
            if is_virtual_connector_name(conn.name) {
                connected_virtual = true;
            }
            continue;
        }
        let active = conn.enabled.unwrap_or(true);
        if is_internal {
            connected_internal = true;
            active_internal |= active;
        } else {
            connected_external = true;
            let label = short_drm_connector_name(conn.name);
            if connected_external_label.is_none() {
                connected_external_label = label.clone();
            }
            if active {
                active_external = true;
                if active_external_label.is_none() {
                    active_external_label = label;
                }
            }
        }
    }

    match (active_internal, active_external) {
        (true, true) => DisplayTopology::Dual { refresh_mhz: None },
        (true, false) => DisplayTopology::Internal { refresh_mhz: None },
        (false, true) => DisplayTopology::DockedExternal {
            connector: active_external_label,
            refresh_mhz: None,
        },
        (false, false) => match (connected_internal, connected_external) {
            (true, true) => DisplayTopology::Dual { refresh_mhz: None },
            (true, false) => DisplayTopology::Internal { refresh_mhz: None },
            (false, true) => DisplayTopology::DockedExternal {
                connector: connected_external_label,
                refresh_mhz: None,
            },
            (false, false) if connected_virtual => DisplayTopology::Virtual,
            (false, false) => DisplayTopology::Unknown,
        },
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const DRM_MODE_ROTATE_0: u64 = 1;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const DRM_MODE_ROTATE_90: u64 = 2;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const DRM_MODE_ROTATE_270: u64 = 8;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const MAX_PLANES_JSON_BYTES: usize = 64 * 1024;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const MAX_PLANES_RECORDS: usize = 256;

/// Single plane record emitted by the read-only `libexec/odin3-planes` helper.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, serde::Deserialize)]
struct OdinPlaneJson {
    #[serde(rename = "type")]
    kind: String,
    crtc: u32,
    fb: u32,
    stable: bool,
    rotation_mask: u64,
    destination: [u32; 2],
    #[serde(default)]
    panel_crtc: u32,
    #[serde(default)]
    buffer: Option<[u32; 2]>,
}

/// Target-independent input to live DRM direct-scanout classification.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanoutProbeInput<'a> {
    VirtualOutput,
    Json(&'a [u8]),
    TimedOut,
    Unavailable,
}

/// Parse bounded NDJSON (or JSON array) output from `libexec/odin3-planes` into a
/// read-only direct-scanout classification.
///
/// On Odin 3 under Sway Vulkan (`--lab-on`):
/// - Hardware direct scanout: single stable primary plane on the internal portrait panel
///   CRTC with quarter-turn DPU rotation (`rotation_mask` 8 = 270° or 2 = 90°),
///   landscape client buffer `[1920, 1080]` scanned onto portrait destination `[1080, 1920]`,
///   and no active overlay plane.
/// - GPU composite: stable primary plane at `rotation_mask == 1` (`0°`) with matching
///   `buffer == destination` (e.g. `[1080, 1920]`), or an active overlay plane on the CRTC.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_drm_scanout_json(raw: &[u8]) -> DirectScanoutStatus {
    if raw.is_empty() || raw.len() > MAX_PLANES_JSON_BYTES {
        return DirectScanoutStatus::Unavailable;
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return DirectScanoutStatus::Unavailable;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return DirectScanoutStatus::Unavailable;
    }

    let planes: Vec<OdinPlaneJson> = if trimmed.starts_with('[') {
        let Ok(parsed) = serde_json::from_str::<Vec<OdinPlaneJson>>(trimmed) else {
            return DirectScanoutStatus::Unavailable;
        };
        if parsed.len() > MAX_PLANES_RECORDS {
            return DirectScanoutStatus::Unavailable;
        }
        parsed
    } else {
        let mut parsed = Vec::new();
        for line in trimmed.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if parsed.len() >= MAX_PLANES_RECORDS {
                return DirectScanoutStatus::Unavailable;
            }
            let Ok(record) = serde_json::from_str::<OdinPlaneJson>(line) else {
                return DirectScanoutStatus::Unavailable;
            };
            parsed.push(record);
        }
        parsed
    };

    let active: Vec<&OdinPlaneJson> = planes.iter().filter(|p| p.crtc != 0 && p.fb != 0).collect();
    if active.is_empty() {
        return DirectScanoutStatus::Unavailable;
    }

    let mut panel_crtc: u32 = 0;
    for plane in &active {
        if plane.panel_crtc != 0 {
            if panel_crtc != 0 && panel_crtc != plane.panel_crtc {
                return DirectScanoutStatus::Unavailable;
            }
            panel_crtc = plane.panel_crtc;
        }
    }

    let target_crtc = if panel_crtc != 0 {
        panel_crtc
    } else {
        let first = active[0].crtc;
        if active.iter().any(|p| p.crtc != first) {
            return DirectScanoutStatus::Unconfirmed;
        }
        first
    };

    let mut primaries: Vec<&OdinPlaneJson> = Vec::new();
    let mut has_overlay = false;
    for plane in active.into_iter().filter(|p| p.crtc == target_crtc) {
        match plane.kind.trim().to_ascii_lowercase().as_str() {
            "primary" => primaries.push(plane),
            "overlay" => has_overlay = true,
            "cursor" => {}
            _ => {}
        }
    }

    if primaries.is_empty() {
        return DirectScanoutStatus::Unavailable;
    }
    if primaries.len() > 1 {
        return DirectScanoutStatus::Unconfirmed;
    }

    let primary = primaries[0];
    if !primary.stable {
        return DirectScanoutStatus::Unconfirmed;
    }
    let Some(buffer) = primary.buffer else {
        return DirectScanoutStatus::Unconfirmed;
    };
    let [bw, bh] = buffer;
    let [dw, dh] = primary.destination;
    if bw == 0 || bh == 0 || dw == 0 || dh == 0 {
        return DirectScanoutStatus::Unconfirmed;
    }

    let rotated_quarter_turn = matches!(primary.rotation_mask, DRM_MODE_ROTATE_90 | DRM_MODE_ROTATE_270);
    // Accept both native 1:1 (1920x1080 -> 1080x1920) and hardware-scaled quarter-turn
    // primary-plane scanout within SM8750 msm_dpu inline-rotation limits (bw <= dh && bh <= 1088).
    let rotated_geometry_valid = (bw == dh && bh == dw && bw != bh)
        || (bw <= dh && bh <= 1088 && dw < dh);
    if !has_overlay && rotated_quarter_turn && rotated_geometry_valid {
        return DirectScanoutStatus::HardwareDirect {
            rotation_mask: primary.rotation_mask,
            buffer,
            destination: primary.destination,
        };
    }

    if has_overlay || (primary.rotation_mask == DRM_MODE_ROTATE_0 && buffer == primary.destination) {
        return DirectScanoutStatus::GpuComposite { buffer };
    }

    DirectScanoutStatus::Unconfirmed
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn classify_drm_scanout_probe(input: ScanoutProbeInput<'_>) -> DirectScanoutStatus {
    match input {
        ScanoutProbeInput::VirtualOutput => DirectScanoutStatus::VirtualOutput,
        ScanoutProbeInput::Json(raw) => parse_drm_scanout_json(raw),
        ScanoutProbeInput::TimedOut | ScanoutProbeInput::Unavailable => {
            DirectScanoutStatus::Unavailable
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn classify_live_planes_probe(
    probe: &crate::odin_sway::drm_probe::LiveScanoutProbe,
) -> DirectScanoutStatus {
    use crate::odin_sway::drm_probe::LiveScanoutProbe;
    match probe {
        LiveScanoutProbe::VirtualOutput => classify_drm_scanout_probe(ScanoutProbeInput::VirtualOutput),
        LiveScanoutProbe::Snapshot(raw) => classify_drm_scanout_probe(ScanoutProbeInput::Json(raw)),
        LiveScanoutProbe::TimedOut => classify_drm_scanout_probe(ScanoutProbeInput::TimedOut),
        LiveScanoutProbe::Unavailable => classify_drm_scanout_probe(ScanoutProbeInput::Unavailable),
    }
}

/// Reconcile live read-only DRM plane status with Sway feedback and display topology.
/// Virtual sessions always report virtual output and never claim hardware direct scanout.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn merge_scanout_status(
    drm: DirectScanoutStatus,
    sway: Option<DirectScanoutStatus>,
    topology: &DisplayTopology,
) -> DirectScanoutStatus {
    if matches!(topology, DisplayTopology::Virtual)
        || matches!(drm, DirectScanoutStatus::VirtualOutput)
    {
        return match sway {
            Some(DirectScanoutStatus::Virtual(frames)) => DirectScanoutStatus::Virtual(frames),
            _ => DirectScanoutStatus::VirtualOutput,
        };
    }
    if let Some(DirectScanoutStatus::Virtual(frames)) = sway {
        return DirectScanoutStatus::Virtual(frames);
    }
    match drm {
        DirectScanoutStatus::HardwareDirect { .. } => drm,
        DirectScanoutStatus::GpuComposite { .. } => match sway {
            // While QAM is open as an overlay, live DRM sees the composited frame;
            // keep Sway's pre-menu direct-scanout proof if present, else report GPU composite.
            Some(s @ (DirectScanoutStatus::Active { .. } | DirectScanoutStatus::Partial { .. })) => s,
            _ => drm,
        },
        DirectScanoutStatus::Unconfirmed => match sway {
            Some(
                s @ (DirectScanoutStatus::Active { .. }
                | DirectScanoutStatus::Partial { .. }
                | DirectScanoutStatus::Composited { .. }),
            ) => s,
            _ => drm,
        },
        _ => sway.unwrap_or(drm),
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

/// Non-Odin fallback when the platform collector hasn't provided a reading yet.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn merge_sys_battery(mut battery: BatteryTelemetry, percent: Option<u8>, charging: bool) -> BatteryTelemetry {
    if battery.percent.is_none() && percent.is_some() {
        battery.percent = percent;
        // A cached "not charging" flag does not distinguish Full, stopped or
        // discharging, and must not supply a direction for another sample.
        if battery.state == ChargeState::Unknown && charging && battery.power_mw.is_none() {
            battery.state = ChargeState::Charging;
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
    let clean_connector = active_connector.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()
            && trimmed.len() <= 32
            && trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
        .then(|| trimmed.to_owned())
    });
    let virtual_connector = active_connector.is_some_and(is_virtual_connector_name);
    if internal_active && external_active {
        display.topology = DisplayTopology::Dual { refresh_mhz };
    } else if external_active {
        display.topology = DisplayTopology::DockedExternal {
            connector: clean_connector,
            refresh_mhz,
        };
    } else if internal_active {
        display.topology = DisplayTopology::Internal { refresh_mhz };
    } else if virtual_active || virtual_connector {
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
    format!("{}.{}\u{00a0}W", tenths / 10, tenths % 10)
}

pub(super) fn format_duration_compact(secs: u32) -> String {
    if secs < 60 {
        return t!("< 1m").to_owned();
    }
    let total_mins = (u64::from(secs) + 30) / 60;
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
    format_battery_summary_for(battery, false)
}

fn steam_battery_hero(battery: &BatteryTelemetry) -> super::super::steam_ui::qam::performance::BatteryHero {
    super::super::steam_ui::qam::performance::BatteryHero {
        percent: battery.percent,
        full: battery.state == ChargeState::Full,
        charging: battery.state == ChargeState::Charging,
        fault: battery.fault,
        low: battery.low,
        ac: battery.ac.or_else(|| battery.ac_input_mw.map(|_| true)),
    }
}

fn format_battery_summary_for(battery: &BatteryTelemetry, steam: bool) -> String {
    use super::super::steam_ui::qam::performance::battery_full_label;
    if battery.percent.is_none()
        && battery.state == ChargeState::Unknown
        && battery.power_mw.is_none()
        && battery.remaining_secs.is_none()
        && battery.temp_tenths_c.is_none()
        && !battery.fault
        && !(steam && (battery.low || battery.ac == Some(true) || battery.ac_input_mw.is_some()))
    {
        return t!("Unavailable").to_owned();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(pct) = battery.percent {
        parts.push(format!("{pct}%"));
    }
    let hero = steam.then(|| steam_battery_hero(battery));
    let state_label = match battery.state {
        ChargeState::Charging => Some(t!("Charging").to_owned()),
        ChargeState::Discharging => Some(t!("Discharging").to_owned()),
        ChargeState::Full if hero.as_ref().is_some_and(|h| h.shows_full()) => Some(battery_full_label()),
        ChargeState::Full if steam => None,
        ChargeState::Full => Some(t!("Fully charged").to_owned()),
        ChargeState::NotCharging => Some(t!("Not charging").to_owned()),
        ChargeState::Unknown => None,
    };
    parts.extend(state_label);
    let mut metrics = battery.detail_readout();
    if steam {
        // Battery terminal power and metered charger input have separate
        // labels. An explicitly online but unmetered supply has no watts.
        if metrics.system_power_watts.is_some() {
            metrics.terminal_watts = None;
        }
        metrics.system_power_watts = None;
    }
    if let Some(text) = metrics.text() {
        parts.push(text);
    }
    if steam && !battery.fault && battery.ac != Some(false) {
        if let Some(ac_watts) = metrics.ac_input_watts {
            use super::super::perf_hud_layout::format_watts;
            parts.push(format!("{}: {}", t!("AC"), format_watts(Some(ac_watts))));
        } else if battery.ac == Some(true) {
            parts.push(t!("AC").to_owned());
        }
    }
    if !battery.fault && hero.as_ref().is_some_and(|h| h.is_low()) {
        parts.push(t!("Low battery").to_owned());
    }
    if battery.fault {
        parts.push(t!("Battery fault").to_owned());
    } else if let Some(secs) = battery.remaining_secs
        && matches!(battery.state, ChargeState::Charging | ChargeState::Discharging)
    {
        let compact = format_duration_compact(secs);
        let eta = match battery.state {
            ChargeState::Charging => t!("{time} to full", time = compact),
            _ => t!("{time} left", time = compact),
        };
        parts.push(eta);
    }
    if parts.is_empty() {
        t!("Unavailable").to_owned()
    } else {
        parts.join(" · ")
    }
}

pub(super) fn format_battery_eta_note(battery: &BatteryTelemetry) -> Option<String> {
    if battery.fault {
        return None;
    }
    let secs = battery.remaining_secs?;
    let eta = format_duration_compact(secs);
    match battery.state {
        ChargeState::Charging => Some(t!("Estimated charging time: {eta}", eta = eta)),
        ChargeState::Discharging => Some(t!("Estimated battery remaining: {eta}", eta = eta)),
        ChargeState::Full | ChargeState::NotCharging | ChargeState::Unknown => None,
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
            let label = match connector.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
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

fn rotation_degrees_label(rotation_mask: u64) -> Option<&'static str> {
    match rotation_mask {
        1 => Some("0°"),
        2 => Some("90°"),
        4 => Some("180°"),
        8 => Some("270°"),
        _ => None,
    }
}

pub(super) fn format_scanout_summary_for_lang(scanout: DirectScanoutStatus, lang: i18n::Lang) -> String {
    use crate::bigpicture::system::{accessibility::label_for, hardware_info::telemetry_text};
    match scanout {
        DirectScanoutStatus::HardwareDirect {
            rotation_mask,
            buffer: [bw, bh],
            destination: [dw, dh],
        } => {
            let label = label_for!(lang, t!("Hardware direct scanout|DRM evidence"));
            match rotation_degrees_label(rotation_mask) {
                Some(deg) => format!("{label} · {bw}×{bh} → {dw}×{dh} ({deg})"),
                None => format!("{label} · {bw}×{bh} → {dw}×{dh}"),
            }
        }
        DirectScanoutStatus::GpuComposite { buffer: [bw, bh] } => {
            let label = label_for!(lang, t!("GPU composite|DRM evidence"));
            format!("{label} · {bw}×{bh}")
        }
        DirectScanoutStatus::VirtualOutput => label_for!(lang, t!("Virtual output|scanout evidence")).to_owned(),
        DirectScanoutStatus::Active { confirmed, frames } => {
            telemetry_text!(lang, t!("Direct scanout ({confirmed}/{frames})", confirmed = confirmed, frames = frames))
        }
        DirectScanoutStatus::Partial { confirmed, frames } => {
            telemetry_text!(lang, t!("Partial scanout ({confirmed}/{frames})", confirmed = confirmed, frames = frames))
        }
        DirectScanoutStatus::Composited { frames } => {
            telemetry_text!(lang, t!("Composited (0/{frames})", frames = frames))
        }
        DirectScanoutStatus::Unconfirmed => label_for!(lang, t!("Scanout unconfirmed|scanout evidence")).to_owned(),
        DirectScanoutStatus::NoRecentFrames => label_for!(lang, t!("No recent frames|scanout evidence")).to_owned(),
        DirectScanoutStatus::Virtual(frames) => {
            telemetry_text!(lang, t!("Virtual ({frames} frames)|scanout evidence", frames = frames))
        }
        DirectScanoutStatus::Unavailable => label_for!(lang, t!("Status unknown / no feedback")).to_owned(),
    }
}

/// Only the sole confirmed Steam launch has an app/revision key for this
/// producer. Shortcut profile IDs select settings, not frame-generation data.
fn framegen_steam_launch(
    playback: Playback,
    playing: Option<model::AppId>,
    revision: u64,
) -> Option<(model::AppId, u64)> {
    match playback {
        Playback::Steam(app) if app != 0 && revision != 0 && playing == Some(app) => Some((app, revision)),
        _ => None,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_scaling_text(status: crate::odin_sway::game_scaling::Status) -> Option<String> {
    use crate::odin_sway::game_scaling::{FailureKind, Mode, Status};
    let note = match status {
        Status::NoManagedForeground => return None,
        Status::ProviderUnavailable =>
            super::perf_profile::native_phase_caption(client::perf_profile::NativePerfPhase::Unavailable),
        Status::Checking => t!("Not confirmed"),
        Status::ResolutionPending | Status::Pending { .. } => t!("Waiting for a runtime receipt"),
        Status::Ready(_) => t!("Available for this game"),
        Status::Failed { failure, .. } => match failure.kind {
            FailureKind::Rejected => t!("The current request was rejected"),
            FailureKind::TimedOut => t!("The runtime response timed out"),
            FailureKind::Unconfirmed => t!("Not confirmed"),
        },
        Status::Applied(receipt) => {
            let mode = match receipt.mode {
                Mode::Auto => t!("Auto"), Mode::Integer => t!("Integer"),
                Mode::Fit => t!("Fit"), Mode::Stretch => t!("Stretch"), Mode::Fill => t!("Fill"),
            };
            // Sizes are compositor logical rectangles, not display output
            // mode, physical presentation or the sampler's filter.
            return Some(format!("{mode} · {}×{} → {}×{}",
                receipt.source.width, receipt.source.height,
                receipt.destination.width, receipt.destination.height));
        }
    };
    Some(note.to_owned())
}

/// The fallback that displays logical geometry has no authority to label the
/// sampler. Use only this visit's already-scoped read, never a saved request.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_diagnostic_sample(
    visit: Option<QamFrameGenKey>, owner: Option<(u64, u64)>,
    read: Option<(crate::odin_sway::game_scaling::Scope, crate::odin_sway::game_scaling::Status)>,
) -> Option<client::perf_profile::NativeTextureFilter> {
    use crate::odin_sway::game_scaling::{Scope, Status};
    let key = visit?;
    let (scope, Status::Applied(receipt)) = read? else { return None };
    if owner != Some((key.owner, key.login_epoch))
        || Scope::new(key.owner, key.login_epoch, key.launch.0, key.launch.1) != Some(scope)
    {
        return None;
    }
    let context = client::perf_profile::NativePerfContext {
        owner: key.owner, app: key.launch.0, playing_revision: key.launch.1,
    };
    // The same positive commit/lease and requested=configured=sampled proof
    // as the native profile controls. This projection grants no edit action.
    super::perf_profile::NativeFilterCommit::from_applied(context, receipt)?;
    receipt.filter?.sampled
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_filter_status_row(
    rows: &mut DrawerRows<'_>, sample: Option<client::perf_profile::NativeTextureFilter>, lang: i18n::Lang,
) {
    use client::perf_profile::NativeTextureFilter as Filter;
    let value = match sample {
        Some(Filter::Linear) => "Linear",
        Some(Filter::Nearest) => "Pixel",
        Some(Filter::Native) | None => "Not measured",
    };
    let label = format!("Sway · {}", i18n::tr_for_language(lang, "Scaling filter"));
    status_row(rows, "perf-native-game-scaling-filter", icons::SLIDERS, &label,
        i18n::tr_for_language(lang, value), false);
}

fn session_framegen_readout(
    snapshot: Option<&FrameGenSnapshot>,
    scanout: DirectScanoutStatus,
) -> String {
    let Some(snapshot) = snapshot else {
        return t!("Frame generation status unavailable").to_owned();
    };
    format!("{}\n{}",
        format_framegen_summary(snapshot),
        format_scanout_hint(snapshot, scanout.is_hardware_direct(), scanout.is_virtual()),
    )
}

fn playback_framegen_readout(
    playback: Playback,
    diagnostic_allowed: bool,
    report: Option<super::framegen_status::LayerReport>,
    scanout: DirectScanoutStatus,
    steam_skin: bool,
) -> std::borrow::Cow<'static, str> {
    if !diagnostic_allowed {
        return t!("Frame generation status unavailable").into();
    }
    match playback {
        Playback::Idle => t!("No active game").into(),
        Playback::Shortcut { .. } => t!("Running shortcut; frame generation not measured").into(),
        Playback::Multiple => t!("No single game confirmed").into(),
        Playback::Steam(_) => effective_framegen_readout(report, scanout, steam_skin),
    }
}

/// Exact-revision raw snapshot fixture shared by the offline reader tests.
#[cfg(test)]
fn current_layer_report(
    snapshot: Option<&mut TelemetrySnapshot>,
    live_launch: Option<(model::AppId, u64)>,
    now: std::time::SystemTime,
) -> Option<super::framegen_status::LayerReport> {
    snapshot.and_then(|snap| snap.framegen.take_current_readout(live_launch, now))
}

fn effective_framegen_readout(
    report: Option<super::framegen_status::LayerReport>, scanout: DirectScanoutStatus, steam: bool,
) -> std::borrow::Cow<'static, str> {
    effective_framegen_readout_for_lang(report, scanout, steam, i18n::language())
}

fn effective_framegen_readout_for_lang(
    report: Option<super::framegen_status::LayerReport>, scanout: DirectScanoutStatus, steam: bool,
    lang: i18n::Lang,
) -> std::borrow::Cow<'static, str> {
    let tr = |label| i18n::tr_for_language(lang, label);
    if !observed_framegen(report) { return tr("Not confirmed").into(); }
    let observed = tr("Frame generation observed in this launch");
    if steam && scanout.is_hardware_direct() {
        format!("{} · {}", observed, tr("Direct scanout observed")).into()
    } else { observed.into() }
}

pub(super) fn format_scanout_summary(scanout: DirectScanoutStatus) -> String {
    format_scanout_summary_for_lang(scanout, i18n::language())
}

#[cfg(test)]
pub(super) fn format_compositor_summary(compositor: CompositorKind, scanout: DirectScanoutStatus) -> String {
    let comp = compositor_label(compositor);
    let scan = format_scanout_summary(scanout);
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

/// Converts a live read-only `TelemetrySnapshot` plus optional native/framegen FPS
/// readings into a `PerfHudSnapshot` for the 5-level SteamOS Performance HUD.
/// `native_fps` and `framegen_output_fps` are strictly preserved as separate fields.
#[cfg(test)]
pub(super) fn build_perf_hud_snapshot(
    telemetry: &TelemetrySnapshot,
    native_fps: Option<f32>,
    framegen_output_fps: Option<f32>,
    frametime_ms: Option<f32>,
) -> PerfHudSnapshot {
    let mut snap = PerfHudSnapshot {
        native_fps,
        framegen_output_fps,
        frametime_ms,
        cpu_temp_c: telemetry.thermals.cpu_tenths_c.map(|t| f32::from(t) / 10.0),
        gpu_temp_c: telemetry.thermals.gpu_tenths_c.map(|t| f32::from(t) / 10.0),
        battery_percent: telemetry.battery.percent.map(f32::from),
        pack: telemetry.battery.pack_readout(),
        battery_eta_mins: telemetry.battery.remaining_secs.map(|s| s / 60),
        scanout_mode: Some(format_scanout_summary(telemetry.scanout)),
        ..Default::default()
    };
    if let Some(ms) = frametime_ms {
        snap.push_frametime(ms);
    }
    snap
}

// Only authenticated launch/renderer evidence may change this caption.
// A saved preference, observed FPS and panel Hz are deliberately not inputs.
pub(super) fn frame_limit_caption(
    selected: client::perf_profile::FpsLimit,
    source: Option<client::perf_profile::LaunchFrameLimitSource>,
    pacing: client::perf_profile::NativePerfPhase,
) -> String {
    use client::perf_profile::{LaunchFrameLimitSource as Source, NativePerfPhase as Phase};
    let note = match source {
        Some(Source::AuroraStaticRequest { fps }) if fps != 0 => {
            let launch = t!("Frame limit requested at launch: {fps} FPS", fps = fps);
            return if selected.as_u32() == Some(fps) { launch } else {
                format!("{launch} · {}", t!("Restart the game to change the launch frame limit"))
            };
        }
        Some(Source::ExternalRequest) => super::perf_profile::native_phase_caption(Phase::Delegated),
        Some(Source::NoKnownProcessRequest) => match pacing {
            Phase::Restored if selected.as_u32().is_none() => t!("In-game frame pacing released"),
            Phase::Applied { sequence } if sequence != 0 && selected.as_u32().is_some() =>
                super::perf_profile::native_phase_caption(pacing),
            Phase::Pending | Phase::Ready | Phase::NextLaunch | Phase::Selected | Phase::Rejected
            | Phase::TimedOut | Phase::Delegated => super::perf_profile::native_phase_caption(pacing),
            _ => t!("Readback unavailable"),
        },
        _ => t!("Readback unavailable"),
    };
    format!("{} · {note}", t!("FPS limit"))
}

fn format_frame_pacing_summary(selected: Option<PerfOverlayLevel>, telemetry: &TelemetrySnapshot) -> String {
    // The scoped profile preference is not a compositor-presented receipt.
    let mut parts = vec![selected.map_or_else(|| t!("Not confirmed").to_owned(), |level| {
        format!("{}: {}", t!("Selected"), level.label(HudLocale::current()))
    })];
    if let Some(mw) = telemetry.battery.power_mw.filter(|_| !telemetry.battery.fault) {
        parts.push(format!("{} {}", t!("Battery"), format_watts(mw)));
    }
    if telemetry.scanout.is_hardware_direct() {
        parts.push(t!("Direct scanout").to_owned());
    }
    parts.join(" · ")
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

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn scan_linux_battery_uevents() -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten().take(MAX_POWER_SUPPLIES) {
        let name = entry.file_name();
        if let Some(name) = name.to_str().filter(|n| sane_sysfs_name(n)) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let path = std::path::Path::new("/sys/class/power_supply")
                .join(&name)
                .join("uevent");
            (name, path)
        })
        .collect()
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn collect_linux_battery() -> BatteryTelemetry {
    static BATTERY_UEVENTS: std::sync::OnceLock<Vec<(String, std::path::PathBuf)>> =
        std::sync::OnceLock::new();
    let cached = BATTERY_UEVENTS.get();
    let owned;
    let paths: &[(String, std::path::PathBuf)] = if let Some(list) = cached {
        list.as_slice()
    } else {
        owned = scan_linux_battery_uevents();
        if !owned.is_empty() {
            let _ = BATTERY_UEVENTS.set(owned.clone());
        }
        owned.as_slice()
    };
    let mut rows = Vec::with_capacity(paths.len());
    for (name, path) in paths {
        let content = read_sysfs_readonly(path, MAX_SYSFS_BYTES);
        use super::super::perf_hud_layout::ExternalInput;
        if let Some(dir) = path.parent() {
            let field = |key: &str| read_sysfs_readonly(&dir.join(key), 64);
            let kind = content.as_deref().and_then(|s| uevent_field(s, "TYPE")).map(str::to_owned)
                .or_else(|| field("type"));
            if let Some(kind) = kind && ExternalInput::needs_fields(&kind, content.as_deref().unwrap_or_default()) {
                if let Some(row) = ExternalInput::fallback_row(name, kind.trim(), field) { rows.push(row); }
                continue;
            }
        }
        if let Some(content) = content {
            rows.push(format!("POWER_SUPPLY_NAME={name}\n{content}"));
        }
    }
    select_system_battery(rows.iter().map(String::as_str))
}

#[cfg(any(test, target_os = "linux"))]
enum ThermalSensorIdentity {
    Zone(std::path::PathBuf),
    Hwmon {
        name: std::path::PathBuf,
        label: std::path::PathBuf,
    },
}

#[cfg(any(test, target_os = "linux"))]
struct ThermalSensorPath {
    input: std::path::PathBuf,
    identity: ThermalSensorIdentity,
}

#[cfg(any(test, target_os = "linux"))]
impl ThermalSensorPath {
    fn domain(&self, read: &impl Fn(&std::path::Path, usize) -> Option<String>) -> Option<ThermalDomain> {
        match &self.identity {
            ThermalSensorIdentity::Zone(kind) => classify_thermal_zone(&read(kind, 128)?),
            ThermalSensorIdentity::Hwmon { name, label } => {
                let name = read(name, 128)?;
                read(label, 128)
                    .as_deref()
                    .and_then(classify_thermal_zone)
                    .or_else(|| classify_thermal_zone(&name))
            }
        }
    }

    fn sample(
        &self, expected: Option<ThermalDomain>,
        read: &impl Fn(&std::path::Path, usize) -> Option<String>,
    ) -> Option<(ThermalDomain, i16)> {
        let domain = self.domain(read)?;
        if expected.is_some_and(|expected| expected != domain) {
            return None;
        }
        let tenths = parse_thermal_millic(&read(&self.input, 64)?)?;
        // A class index may be rebound during the read. Never report a
        // temperature if the metadata disagrees with this sample's domain.
        (self.domain(read) == Some(domain)).then_some((domain, tenths))
    }
}

#[cfg(any(test, target_os = "linux"))]
fn record_thermal_sample(readings: &mut ThermalTelemetry, domain: ThermalDomain, tenths: i16) {
    let hotspot = match domain {
        ThermalDomain::Cpu => &mut readings.cpu_tenths_c,
        ThermalDomain::Gpu => &mut readings.gpu_tenths_c,
    };
    *hotspot = Some(hotspot.map_or(tenths, |prev| prev.max(tenths)));
}

#[cfg(any(test, target_os = "linux"))]
const THERMAL_RESCAN_INTERVAL: Duration = Duration::from_secs(6);

#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct ThermalProbe {
    sensors: Vec<(ThermalSensorPath, ThermalDomain)>,
    last_scan: Option<Instant>,
}

#[cfg(any(test, target_os = "linux"))]
impl ThermalProbe {
    fn collect(
        &mut self, now: Instant, thermal: &std::path::Path, hwmon: &std::path::Path,
        read: &impl Fn(&std::path::Path, usize) -> Option<String>,
    ) -> ThermalTelemetry {
        let mut readings = ThermalTelemetry::default();
        let mut invalid = false;
        for (sensor, expected) in &self.sensors {
            if let Some((domain, tenths)) = sensor.sample(Some(*expected), read) {
                record_thermal_sample(&mut readings, domain, tenths);
            } else {
                invalid = true;
            }
        }
        let needs_scan = invalid || readings.cpu_tenths_c.is_none() || readings.gpu_tenths_c.is_none();
        if needs_scan && self.last_scan.is_none_or(|at| now.duration_since(at) >= THERMAL_RESCAN_INTERVAL) {
            self.last_scan = Some(now);
            return self.rediscover(thermal, hwmon, read);
        }
        readings
    }

    fn rediscover(
        &mut self, thermal: &std::path::Path, hwmon: &std::path::Path,
        read: &impl Fn(&std::path::Path, usize) -> Option<String>,
    ) -> ThermalTelemetry {
        self.sensors.clear();
        let mut readings = ThermalTelemetry::default();
        if let Ok(entries) = std::fs::read_dir(thermal) {
            for entry in entries.take(MAX_THERMAL_ZONES).flatten() {
                if !entry.file_name().to_str().is_some_and(|name| name.starts_with("thermal_zone")) {
                    continue;
                }
                let dir = entry.path();
                let sensor = ThermalSensorPath {
                    input: dir.join("temp"),
                    identity: ThermalSensorIdentity::Zone(dir.join("type")),
                };
                if let Some((domain, tenths)) = sensor.sample(None, read) {
                    record_thermal_sample(&mut readings, domain, tenths);
                    self.sensors.push((sensor, domain));
                }
            }
        }

        let has_cpu = readings.cpu_tenths_c.is_some();
        let has_gpu = readings.gpu_tenths_c.is_some();
        if has_cpu && has_gpu {
            return readings;
        }

        // Thermal zones keep priority, but sentinel or unreadable zones
        // should not mask a usable hwmon channel of the same domain.
        if let Ok(entries) = std::fs::read_dir(hwmon) {
            for entry in entries.take(MAX_HWMON_DEVS).flatten() {
                let dir = entry.path();
                for idx in 1..=8 {
                    let input = dir.join(format!("temp{idx}_input"));
                    if !input.is_file() {
                        continue;
                    }
                    let sensor = ThermalSensorPath {
                        input,
                        identity: ThermalSensorIdentity::Hwmon {
                            name: dir.join("name"),
                            label: dir.join(format!("temp{idx}_label")),
                        },
                    };
                    if let Some((domain, tenths)) = sensor.sample(None, read) {
                        if (domain == ThermalDomain::Cpu && !has_cpu)
                            || (domain == ThermalDomain::Gpu && !has_gpu)
                        {
                            record_thermal_sample(&mut readings, domain, tenths);
                            self.sensors.push((sensor, domain));
                        }
                    }
                }
            }
        }
        readings
    }
}

#[cfg(target_os = "linux")]
fn collect_linux_thermals() -> (ThermalTelemetry, Option<Instant>) {
    use std::{path::Path, sync::Mutex};
    // Keep the throttle shared across blocking workers, not tied to a frame
    // or to the lifetime of one tab visit.
    static PROBE: Mutex<ThermalProbe> = Mutex::new(ThermalProbe { sensors: Vec::new(), last_scan: None });
    let Ok(mut probe) = PROBE.lock() else { return (ThermalTelemetry::default(), None) };
    // Stamp after acquiring the probe, before either sensor is sampled. This
    // is a conservative common age for both independently observed readings.
    let sampled_at = Instant::now();
    let thermals = probe.collect(sampled_at, Path::new("/sys/class/thermal"), Path::new("/sys/class/hwmon"), &read_sysfs_readonly);
    (thermals, Some(sampled_at))
}

#[cfg(test)]
mod thermal_probe_tests {
    use super::*;
    use std::{fs, path::{Path, PathBuf}};

    #[cfg(target_os = "linux")]
    use super::read_sysfs_readonly as read_fixture;

    #[cfg(not(target_os = "linux"))]
    fn read_fixture(path: &Path, limit: usize) -> Option<String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        fs::File::open(path).ok()?.take(limit as u64).read_to_end(&mut bytes).ok()?;
        String::from_utf8(bytes).ok()
    }

    struct Fixture {
        _root: tempfile::TempDir,
        thermal: PathBuf,
        hwmon: PathBuf,
        probe: ThermalProbe,
        start: Instant,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let thermal = root.path().join("thermal");
            let hwmon = root.path().join("hwmon");
            fs::create_dir(&thermal).unwrap();
            fs::create_dir(&hwmon).unwrap();
            Self { _root: root, thermal, hwmon, probe: ThermalProbe::default(), start: Instant::now() }
        }

        fn zone(&self, id: usize, kind: &str, temp: &str) -> PathBuf {
            let path = self.thermal.join(format!("thermal_zone{id}"));
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("type"), kind).unwrap();
            fs::write(path.join("temp"), temp).unwrap();
            path
        }

        fn hwmon(&self, name: &str, label: &str, temp: &str) {
            let dir = self.hwmon.join("hwmon0");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("name"), name).unwrap();
            fs::write(dir.join("temp1_label"), label).unwrap();
            fs::write(dir.join("temp1_input"), temp).unwrap();
        }

        fn collect(&mut self, elapsed: Duration) -> ThermalTelemetry {
            self.probe.collect(self.start + elapsed, &self.thermal, &self.hwmon, &read_fixture)
        }
    }

    #[test]
    fn empty_start_recovers_once_after_cooldown() {
        let mut f = Fixture::new();
        assert_eq!(f.collect(Duration::ZERO), ThermalTelemetry::default());
        f.zone(0, "cpu-thermal", "51200");
        f.zone(1, "gpu-thermal", "40800");
        for ms in [1, 10, 100, 500, 1_000, 5_999] {
            assert_eq!(f.collect(Duration::from_millis(ms)), ThermalTelemetry::default());
            assert_eq!(f.probe.last_scan, Some(f.start));
        }
        let due = THERMAL_RESCAN_INTERVAL;
        assert_eq!(f.collect(due), ThermalTelemetry { cpu_tenths_c: Some(512), gpu_tenths_c: Some(408) });
        assert_eq!(f.probe.last_scan, Some(f.start + due));
        assert_eq!(f.collect(2 * due).gpu_tenths_c, Some(408));
        assert_eq!(f.probe.last_scan, Some(f.start + due), "healthy samples do not scan");
    }

    #[test]
    fn resume_renumbers_a_missing_zone_without_losing_cpu() {
        let mut f = Fixture::new();
        f.zone(2, "cpuss-0", "50000");
        let gpu = f.zone(3, "gpuss-0", "45000");
        assert_eq!(f.collect(Duration::ZERO).gpu_tenths_c, Some(450));
        fs::rename(gpu, f.thermal.join("thermal_zone17")).unwrap();
        assert_eq!(f.collect(Duration::from_secs(1)), ThermalTelemetry { cpu_tenths_c: Some(500), gpu_tenths_c: None });
        assert_eq!(f.collect(THERMAL_RESCAN_INTERVAL).gpu_tenths_c, Some(450));
    }

    #[test]
    fn reused_index_is_never_reported_as_the_old_domain() {
        let mut f = Fixture::new();
        f.zone(0, "cpu-thermal", "49000");
        f.zone(1, "gpu-thermal", "46500");
        assert_eq!(f.collect(Duration::ZERO).gpu_tenths_c, Some(465));
        f.zone(1, "cpuss-1", "78100");
        assert_eq!(f.collect(Duration::from_secs(1)), ThermalTelemetry { cpu_tenths_c: Some(490), gpu_tenths_c: None });
        assert_eq!(f.collect(THERMAL_RESCAN_INTERVAL), ThermalTelemetry { cpu_tenths_c: Some(781), gpu_tenths_c: None });
    }

    #[test]
    fn cpu_continues_while_gpu_recovers_via_hwmon_and_revalidates_label() {
        let mut f = Fixture::new();
        f.zone(0, "cpu-thermal", "43000");
        f.zone(1, "gpu-thermal", "-273000");
        assert_eq!(f.collect(Duration::ZERO), ThermalTelemetry { cpu_tenths_c: Some(430), gpu_tenths_c: None });
        f.hwmon("generic", "adreno-thermal", "59200");
        let due = THERMAL_RESCAN_INTERVAL;
        assert_eq!(f.collect(due), ThermalTelemetry { cpu_tenths_c: Some(430), gpu_tenths_c: Some(592) });
        f.hwmon("generic", "cpu-thermal", "86300");
        assert_eq!(f.collect(due + Duration::from_secs(1)), ThermalTelemetry { cpu_tenths_c: Some(430), gpu_tenths_c: None });
        assert_eq!(f.collect(2 * due), ThermalTelemetry { cpu_tenths_c: Some(430), gpu_tenths_c: None });
    }

    #[test]
    fn discards_reading_if_domain_changes_during_the_sample() {
        let mut f = Fixture::new();
        f.zone(0, "cpuss-0", "47300");
        let gpu = f.zone(1, "gpuss-0", "43000");
        assert_eq!(f.collect(Duration::ZERO).gpu_tenths_c, Some(430));
        let sample = f.probe.collect(f.start + Duration::from_secs(1), &f.thermal, &f.hwmon, &|path, limit| {
            if path == gpu.join("temp") {
                fs::write(gpu.join("type"), "cpuss-1").unwrap();
                return Some("79300".to_owned());
            }
            read_fixture(path, limit)
        });
        assert_eq!(sample, ThermalTelemetry { cpu_tenths_c: Some(473), gpu_tenths_c: None });
    }
}

#[cfg(target_os = "linux")]
fn cached_local_decky_count() -> DeckyPluginsStatus {
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;

    struct DeckyCountCache {
        plugins_dir: std::path::PathBuf,
        mtime: Option<SystemTime>,
        status: DeckyPluginsStatus,
    }

    static CACHE: OnceLock<Mutex<Option<DeckyCountCache>>> = OnceLock::new();
    let plugins_dir = directories::BaseDirs::new()
        .map(|b| b.home_dir().join("homebrew").join("plugins"));
    let current_mtime = plugins_dir
        .as_deref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());

    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock()
        && let Some(cached) = guard.as_ref()
        && plugins_dir.as_deref() == Some(cached.plugins_dir.as_path())
        && cached.mtime.is_some()
        && cached.mtime == current_mtime
    {
        return cached.status;
    }

    let status = super::decky::scan_local_plugin_count();
    if let (Some(dir), Ok(mut guard)) = (plugins_dir, lock.lock()) {
        *guard = Some(DeckyCountCache {
            plugins_dir: dir,
            mtime: current_mtime,
            status,
        });
    }
    status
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

fn qam_uses_system_battery(steam_skin: bool, compositor: CompositorKind) -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && steam_skin && compositor == CompositorKind::SwayVulkan
}

fn collect_snapshot_blocking(
    isolated: bool,
    playing: Option<model::AppId>,
    scope: Option<((model::AppId, u64), std::time::SystemTime)>,
) -> TelemetrySnapshot {
    let compositor = detect_compositor_from_env();
    if isolated {
        return TelemetrySnapshot {
            compositor,
            ..Default::default()
        };
    }
    let framegen = {
        let mut snapshot = detect_framegen_live();
        snapshot.launch = scope.map(|(launch, _)| launch);
        #[cfg(target_os = "linux")]
        { snapshot.report = scope.and_then(|(app, since)| super::framegen_status::read_layer_report(app, since)); }
        #[cfg(not(target_os = "linux"))]
        { let _ = scope; snapshot.report = None; }
        snapshot
    };
    let virtual_env = detect_virtual_output_from_env();
    #[cfg(target_os = "linux")]
    {
        let topology = if virtual_env {
            DisplayTopology::Virtual
        } else {
            collect_linux_drm_topology()
        };
        let scanout = if matches!(topology, DisplayTopology::Virtual) {
            DirectScanoutStatus::VirtualOutput
        } else {
            DirectScanoutStatus::Unavailable
        };
        let thermal_observed_at;
        TelemetrySnapshot {
            turnip_config: playing.and_then(|app| client::odin_turnip::load(app).ok())
                .map(|settings| settings.config_readout()),
            #[cfg(any(test, target_arch = "aarch64"))]
            plane_observed_at: None,
            #[cfg(any(test, target_arch = "aarch64"))]
            plane_layer: None,
            armada: read_armada_sample(),
            // Both Odin QAM skins consume the existing SystemStatus worker
            // ticket. Do not start a second independent battery sample.
            #[cfg(target_arch = "aarch64")]
            battery: BatteryTelemetry::default(),
            #[cfg(not(target_arch = "aarch64"))]
            battery: collect_linux_battery(),
            thermals: {
                let (values, sampled_at) = collect_linux_thermals();
                thermal_observed_at = sampled_at;
                values
            },
            thermal_observed_at,
            display: DisplayTelemetry {
                topology,
                hdr: HdrStatus::Unknown,
            },
            compositor,
            scanout,
            framegen,
            decky: cached_local_decky_count(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = playing;
        let topology = if virtual_env {
            DisplayTopology::Virtual
        } else {
            DisplayTopology::Unknown
        };
        let scanout = if virtual_env {
            DirectScanoutStatus::VirtualOutput
        } else {
            DirectScanoutStatus::Unavailable
        };
        TelemetrySnapshot {
            display: DisplayTelemetry {
                topology,
                hdr: HdrStatus::Unknown,
            },
            compositor,
            scanout,
            framegen,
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

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn should_probe_planes(
    force: bool,
    last_topology: Option<&DisplayTopology>,
    current_topology: &DisplayTopology,
) -> bool {
    force || last_topology.is_none_or(|prev| prev != current_topology)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn plan_framegen_planes(
    force: bool,
    last_topology: Option<&DisplayTopology>,
    previous_layer: Option<super::framegen_status::QamPlaneLayer>,
    snapshot: &mut TelemetrySnapshot,
    mut evidence: super::framegen_status::QamCounterWindow,
    report: Option<(std::time::SystemTime, super::framegen_status::LayerReport)>,
) -> bool {
    let was_live_fg = evidence.is_advancing();
    let live_fg = evidence.observe(report);
    snapshot.plane_layer = report.and_then(|(_, layer)| layer.qam_plane_layer());
    let layer_changed = previous_layer != snapshot.plane_layer;
    should_probe_planes(
        force || live_fg || was_live_fg != live_fg || layer_changed,
        last_topology,
        &snapshot.display.topology,
    )
}

// ---- Lifecycle-managed Panel ----

#[derive(Clone, Copy, PartialEq, Eq)]
struct QamFrameGenKey {
    owner: u64,
    login_epoch: u64,
    launch: (model::AppId, u64),
    viewport: egui::ViewportId,
    configure: u64,
    page: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct QamOutputStamp {
    connection: u64,
    output: u32,
    resource: u32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
enum QamOutputEvidence {
    Checking,
    Unavailable,
    Pending(QamOutputStamp),
    Verified(QamOutputStamp),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn qam_output_evidence(status: crate::odin_sway::game_scaling::Status) -> QamOutputEvidence {
    use crate::odin_sway::game_scaling::Status;
    use QamOutputEvidence::*;
    let (ticket, pending) = match status {
        Status::Ready(ticket) | Status::Failed { retry_ready: Some(ticket), .. } => (ticket, false),
        Status::Applied(receipt) => (receipt.ticket, false),
        Status::Pending { ticket, .. } => (ticket, true),
        Status::ProviderUnavailable | Status::NoManagedForeground
            | Status::Failed { retry_ready: None, .. } => return Unavailable,
        Status::Checking | Status::ResolutionPending => return Checking,
    };
    if ticket.connection_generation == 0 || ticket.output_generation == 0
        || ticket.resource_generation == 0 { return Checking; }
    let stamp = QamOutputStamp { connection: ticket.connection_generation,
        output: ticket.output_generation, resource: ticket.resource_generation };
    if pending { Pending(stamp) } else { Verified(stamp) }
}

struct QamFrameGenVisit {
    key: QamFrameGenKey,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    output_stamp: Option<QamOutputStamp>,
    // Unbound never disables launch-scoped readback; only loss after proof does.
    lost_output: bool,
    output_sample_after: Option<Instant>,
    retry_after_setback: Option<Instant>,
    epoch: super::framegen_status::QamReportEpoch,
    frame: u64,
    since: std::time::SystemTime,
    counter: super::framegen_status::QamCounterWindow,
    report_lifetime: super::framegen_status::ReportLifetime,
}

#[derive(Default)]
pub(super) struct Panel {
    lifecycle: Lifecycle,
    profile_history: ProfileReadback,
    profile_readout: Option<(ProfileSource, ReadbackTier)>,
    readback_owner: Option<(u64,u64)>,
    full_battery_hit: FullBatteryHit,
    timing_published: Option<(egui::Context, TimingSample)>,
    playing_scope: Option<(Option<model::AppId>, u64)>,
    scope_started: Option<std::time::SystemTime>,
    framegen_visit: Option<QamFrameGenVisit>,
    framegen_published: Option<(egui::Context, egui::ViewportId, u64)>,
    wake_epoch: u64,
    snapshot: Option<TelemetrySnapshot>,
    pending: Option<(oneshot::Receiver<TelemetrySnapshot>, JoinHandle<()>)>,
    last_refresh_start: Option<Instant>,
    last_updated: Option<Instant>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    last_planes_topology: Option<DisplayTopology>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Panel {
    fn abort_pending(&mut self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }

    fn revoke_framegen_publication(&mut self) {
        let Some((ctx, viewport, frame)) = self.framegen_published.take() else { return };
        // The existing HUD reader rejects any other viewport/frame itself.
        // Clear this pass too when the drawer closes after painting its body.
        if ctx.viewport_id() == viewport && ctx.cumulative_frame_nr() == frame {
            super::super::perf_hud_layout::publish_hud_observation(&ctx, None);
        }
    }

    fn revoke_timing_publication(&mut self) {
        let Some((ctx, previous)) = self.timing_published.take() else { return; };
        let key = egui::Id::unique(super::framegen_status::TIMING_SAMPLE_KEY);
        ctx.data_mut(|d| {
            if d.get_temp::<TimingSample>(key) == Some(previous) { d.remove::<TimingSample>(key); }
        });
    }

    fn publish_timing(&mut self, ctx: &egui::Context, sample: Option<TimingSample>) {
        self.revoke_timing_publication();
        if let Some(sample) = sample {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(super::framegen_status::TIMING_SAMPLE_KEY),sample));
            self.timing_published = Some((ctx.clone(),sample));
        }
    }

    fn observe_readback_owner(&mut self, owner: Option<(u64,u64)>) {
        if self.readback_owner != owner {
            self.invalidate();
            self.readback_owner = owner;
        }
    }

    fn snapshot_is_current(&self, now: Instant) -> bool {
        self.snapshot.is_some() && self.last_updated.and_then(|at|now.checked_duration_since(at))
            .is_some_and(|age|age < STATUS_MAX_AGE)
    }

    /// Temperature has its own evidence clock; receiving another subsystem's
    /// result, or a delayed thermal receiver, cannot renew this timestamp.
    fn thermal_readback_at(&self, now: Instant) -> Option<(ThermalTelemetry, Duration)> {
        let snapshot = self.snapshot.as_ref()?;
        let age = now.checked_duration_since(snapshot.thermal_observed_at?)?;
        if age >= STATUS_MAX_AGE || snapshot.thermals == ThermalTelemetry::default() {
            return None;
        }
        Some((snapshot.thermals, STATUS_MAX_AGE - age))
    }

    fn render_thermal_readback(&self, rows: &mut DrawerRows<'_>, now: Instant) {
        let thermals = self.thermal_readback_at(now).map(|(values, remaining)| {
            // Schedule from the same time used to authorize the ink. The
            // end-of-body scheduler might run just after this sample expires.
            rows.ui.ctx().request_repaint_after(remaining);
            values
        }).unwrap_or_default();
        // The existing row and its hover use one projected value, including
        // unavailable and independently known CPU-only/GPU-only readings.
        render_thermals(rows, &thermals);
    }

    fn output_sample_unproven(&self) -> bool {
        self.framegen_visit.as_ref()
            .is_some_and(|visit| visit.lost_output || visit.output_sample_after.is_some())
    }

    fn timing_sample(&self, view: &TelemetrySnapshot, now: Instant, allowed: bool) -> Option<TimingSample> {
        let visit = self.framegen_visit.as_ref()?;
        if !allowed || self.output_sample_unproven() || !self.snapshot_is_current(now) {
            return None;
        }
        let refresh_mhz = match &view.display.topology {
            DisplayTopology::Internal { refresh_mhz } | DisplayTopology::DockedExternal { refresh_mhz, .. }
                | DisplayTopology::Dual { refresh_mhz } => *refresh_mhz,
            _ => None,
        };
        Some(TimingSample {
            app: Some(visit.key.launch.0), revision: visit.key.launch.1,
            direct: view.scanout.is_hardware_direct(), refresh_mhz,
            sampled_at: self.last_updated,
        })
    }

    /// Read the same existing source as the hero, without another device query.
    /// A snapshot opening is tied to its exact generation and age. The native
    /// source's cache already rejects stale/wrong-scope reads.
    pub(super) fn full_battery_details(&self, source: FullBatterySource, now: Instant) -> Option<String> {
        let battery = match source {
            FullBatterySource::Snapshot(sampled) => {
                if self.last_updated != Some(sampled) || !self.snapshot_is_current(now) {
                    return None;
                }
                self.snapshot.as_ref()?.battery
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            FullBatterySource::NativeSystem(..) => exact_full_sample(source, current_qam_system_battery()?.0)?,
            #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
            FullBatterySource::NativeSystem(..) => return None,
        };
        steam_battery_hero(&battery).shows_full()
            .then(|| format_battery_summary_for(&battery, true))
    }

    /// Called when leaving the Performance tab, closing QAM, or losing focus.
    /// Drop the receiver and revoke the readout before any later paint.
    pub(super) fn leave(&mut self) {
        self.full_battery_hit = FullBatteryHit::default();
        self.abort_pending();
        self.snapshot = None;
        self.profile_readout = None;
        self.last_updated = None;
        self.last_refresh_start = None;
        self.framegen_visit = None;
        self.revoke_framegen_publication();
        self.revoke_timing_publication();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.last_planes_topology = None;
        }
        self.lifecycle = Lifecycle::Dormant;
    }

    /// Called on session/account/game change to clear cached telemetry.
    pub(super) fn invalidate(&mut self) {
        self.leave();
        self.profile_history = ProfileReadback::default();
        self.playing_scope = None;
        self.scope_started = None;
    }

    fn observe_framegen_visit(
        &mut self, key: Option<QamFrameGenKey>, frame: u64, now: std::time::SystemTime,
    ) {
        match (&mut self.framegen_visit, key) {
            (Some(visit), Some(key)) if visit.key == key
                && (frame == visit.frame || visit.frame.checked_add(1) == Some(frame)) =>
            {
                visit.frame = frame;
                return;
            }
            (None, None) => return,
            _ => {}
        }
        self.leave();
        self.framegen_visit = key.map(|key| QamFrameGenVisit {
            key, frame, since: now, counter: Default::default(), lost_output: false,
            output_sample_after: None, retry_after_setback: None, epoch: Default::default(),
            report_lifetime: Default::default(),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            output_stamp: None,
        });
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn observe_framegen_output(
        &mut self, evidence: QamOutputEvidence, wall: std::time::SystemTime, now: Instant,
    ) {
        use QamOutputEvidence::*;
        let Some(visit) = self.framegen_visit.as_mut() else { return };
        let replacing_bound = visit.output_stamp.is_some() && matches!(&evidence, Verified(_));
        match evidence {
            Checking => return,
            Pending(stamp) if visit.output_stamp.is_none_or(|old| old == stamp) => return,
            Pending(_) | Unavailable => {
                if visit.output_stamp.take().is_none() { return; }
                visit.lost_output = true;
            }
            Verified(stamp) => {
                let previous = visit.output_stamp.replace(stamp);
                if !visit.lost_output && previous.is_none_or(|old| old == stamp) { return; }
                visit.lost_output = false;
            }
        }
        // A pending edit cannot acquire an output. A confirmed reacquisition,
        // even of the same tuple, begins *after* the unbound interval.
        visit.since = wall.max(visit.since).max(visit.epoch.latest().unwrap_or(wall));
        visit.epoch.output_boundary(now);
        visit.counter = Default::default();
        visit.report_lifetime = Default::default();
        visit.output_sample_after = Some(now);
        self.retire_output_projection();
        // Preserve the age of the independent battery/profile snapshot on loss
        // and reacquisition. A direct positive replacement keeps its old refresh policy.
        if replacing_bound { self.last_updated = None; }
        self.lifecycle = Lifecycle::Dormant;
    }

    // Both boundaries must fence the channel before a ready reply can update
    // either the cached layer report or its associated planes.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn poll_with_native_output(&mut self, evidence: QamOutputEvidence, wall: std::time::SystemTime, now: Instant) {
        self.observe_framegen_clock(now, wall);
        self.observe_framegen_output(evidence, wall, now);
        self.poll_pending(now);
    }

    fn observe_framegen_clock(&mut self, now: Instant, wall: std::time::SystemTime) {
        let Some(visit) = self.framegen_visit.as_mut() else { return };
        if !visit.epoch.observe_clock(now, wall) { return; }
        // An unread old receiver is retired even if its sender already won.
        // Rebase only the layer reader: unrelated telemetry keeps its own age.
        visit.since = wall;
        visit.counter = Default::default();
        visit.report_lifetime = Default::default();
        visit.output_sample_after = Some(now);
        visit.retry_after_setback = self.last_refresh_start.max(self.last_updated)
            .and_then(|at| at.checked_add(REFRESH_INTERVAL));
        self.retire_output_projection();
        self.lifecycle = Lifecycle::Dormant;
    }

    fn retire_output_projection(&mut self) {
        self.abort_pending();
        self.revoke_framegen_publication();
        self.revoke_timing_publication();
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.framegen.report = None;
            snapshot.display = DisplayTelemetry::default();
            snapshot.scanout = DirectScanoutStatus::Unconfirmed;
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            {
                snapshot.plane_observed_at = None;
                snapshot.plane_layer = None;
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.last_planes_topology = None; }
    }

    fn qam_framegen_report_at(
        &mut self, wall: std::time::SystemTime, now: Instant,
    ) -> Option<(super::framegen_status::LayerReport, Instant)> {
        // Recheck at consumption as well as before polling the worker.
        self.observe_framegen_clock(now, wall);
        let visit = self.framegen_visit.as_mut()?;
        if visit.lost_output { return None; }
        let launch = visit.key.launch;
        let sample = self.snapshot.as_mut().and_then(|snap| {
            let (stamp, report) = snap.framegen.take_qam_readout_at(launch, visit.since, wall, now)?;
            if visit.epoch.allows(stamp, report) { Some((stamp, report)) } else {
                snap.framegen.report = None;
                None
            }
        });
        let current = visit.report_lifetime.read_qam(sample, launch, now, wall);
        let advancing = visit.counter.observe(current.map(|(stamp, report, _)| (stamp, report)));
        let recovered = visit.epoch.confirm(current.map(|(stamp, _, until)| (stamp, until)), now);
        if !recovered { return None; }
        // Odin's output readback is proven by a fresh planes receipt, not
        // by an LSFG report. Keep the fallback desktop behavior unchanged.
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        if current.is_some() { visit.output_sample_after = None; }
        current.map(|(_, mut report, expires)| {
            // Proving an increment is separate from reporting producer FPS
            // or displaying configuration. Hide an unproved positive total.
            if !advancing && report.generated_count != Some(0) {
                report.generated_count = None;
            }
            (report, expires)
        })
    }

    #[cfg(test)]
    fn qam_framegen_report(
        &mut self, wall: std::time::SystemTime,
    ) -> Option<super::framegen_status::LayerReport> {
        self.qam_framegen_report_at(wall, Instant::now()).map(|(report, _)| report)
    }

    #[cfg(test)]
    pub(super) fn lifecycle(&self) -> Lifecycle {
        self.lifecycle
    }

    fn should_start_refresh(&self, now: Instant, demo: bool, isolated: bool) -> bool {
        if demo || isolated || self.pending.is_some() || self.framegen_visit.as_ref()
            .and_then(|v| v.retry_after_setback).is_some_and(|at| now < at) {
            return false;
        }
        self.lifecycle == Lifecycle::Dormant
            || self.last_updated.is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_INTERVAL)
    }

    fn next_repaint_delay(
        &self, now: Instant, demo: bool, isolated: bool, active: bool,
        framegen_expires: Option<Instant>,
    ) -> Option<Duration> {
        if demo || isolated || !active {
            return None;
        }
        let budget = self.framegen_visit.as_ref().and_then(|v| v.retry_after_setback)
            .filter(|at| *at > now && self.pending.is_none()).map(|at| at.duration_since(now));
        let refresh = budget.or_else(|| (self.lifecycle == Lifecycle::Ready).then(|| {
            let elapsed = self.last_updated
                .map_or(REFRESH_INTERVAL, |t| now.saturating_duration_since(t));
            REFRESH_INTERVAL.saturating_sub(elapsed).max(MIN_REPAINT_DELAY)
        }));
        // An in-flight worker wakes on completion, not at the old report's
        // expiry. Repaint once to retire that evidence even if the read stalls.
        let status_expiry = self.snapshot.as_ref().and(self.last_updated)
            .and_then(|at|at.checked_add(STATUS_MAX_AGE))
            .filter(|&deadline| deadline > now);
        refresh.into_iter()
            .chain(framegen_expires.map(|deadline| deadline.saturating_duration_since(now)))
            .chain(status_expiry.map(|deadline| deadline.saturating_duration_since(now)))
            .chain(self.thermal_readback_at(now).map(|(_, remaining)| remaining))
            .chain(self.profile_history.returning.and_then(|phase| match phase.at(now) {
                ProfileReturn::Waiting { deadline, .. } => deadline.checked_duration_since(now),
                _ => None,
            }))
            .min()
    }

    fn observe_playing(&mut self, playing: Option<model::AppId>, revision: u64) {
        self.observe_playing_at(playing, revision, Instant::now(), std::time::SystemTime::now());
    }

    fn observe_playing_at(&mut self, playing: Option<model::AppId>, revision: u64,
        now: Instant, wall: std::time::SystemTime,
    ) {
        let scope = (playing.filter(|id| *id != 0), revision);
        if self.playing_scope != Some(scope) {
            // Keep a baseline only across consecutive enter/exit events; a missed
            // generation, account reset or wake cannot establish restoration.
            let previous = self.playing_scope;
            let mut history = std::mem::take(&mut self.profile_history);
            if scope.0.is_some() {
                history.restored = false;
                history.distinct_override = false;
                history.last_override_write = None;
                if history.returning.take().is_some() {
                    // The launcher did not verify A's restore before B began.
                    history.baseline = None;
                    history.last_idle_sample = None;
                }
            } else {
                history.begin_return(now);
            }
            self.invalidate();
            if previous.is_some_and(|(prev, rev)| prev.is_none() != scope.0.is_none()
                && rev.checked_add(1) == Some(revision)) { self.profile_history = history; }
            self.playing_scope = Some(scope);
            self.scope_started = Some(wall);
        }
    }

    fn poll_pending(&mut self, now: Instant) {
        let Some((rx, _)) = self.pending.as_mut() else {
            return;
        };
        match rx.try_recv() {
            Ok(snapshot) => {
                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                if let Some(visit) = self.framegen_visit.as_mut()
                    && !visit.lost_output
                    && visit.output_sample_after.zip(snapshot.plane_observed_at)
                        .is_some_and(|(boundary, measured)| measured >= boundary)
                {
                    // Both output and clock boundaries discard the old receiver.
                    // The surviving probe can recover scanout even without LSFG.
                    visit.output_sample_after = None;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.last_planes_topology = Some(snapshot.display.topology.clone());
                }
                let wall = std::time::SystemTime::now();
                self.profile_readout = self.readback_owner
                    .and(self.playing_scope)
                    .zip(self.scope_started)
                    .and_then(|((game, _), started)| self.profile_history.accept(
                        game, snapshot.armada.as_ref(), started, now, wall,
                    ));
                self.snapshot = Some(snapshot);
                self.last_updated = Some(now);
                self.pending = None;
                self.lifecycle = Lifecycle::Ready;
            }
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => {
                // Retry throttling is not evidence: neither a profile nor the
                // previous worker's snapshot becomes fresh after failure.
                self.snapshot = None;
                self.profile_readout = None;
                if self.profile_history.returning.is_none() {
                    self.profile_history = ProfileReadback::default();
                }
                if let Some(visit) = &mut self.framegen_visit {
                    visit.counter.observe(None);
                    let _ = visit.report_lifetime.read_qam(None,visit.key.launch,now,std::time::SystemTime::now());
                }
                self.revoke_framegen_publication();
                self.revoke_timing_publication();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.last_planes_topology = None; }
                self.last_updated = Some(now); // only bound the next retry

                self.pending = None;
                self.lifecycle = Lifecycle::Ready;
            }
        }
    }

    fn start_refresh(&mut self, frame: &Frame<'_>, ctx: egui::Context, isolated: bool, force_planes: bool) {
        self.abort_pending();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let last_planes_topology = self.last_planes_topology.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let previous_planes = self.snapshot.as_ref()
            .map(|s| (s.scanout, s.plane_observed_at, s.plane_layer));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = force_planes;
        let (tx, rx) = oneshot::channel();
        let playing = self.playing_scope.and_then(|(id, _)| id);
        let output_allowed = self.framegen_visit.as_ref().is_none_or(|visit| !visit.lost_output);
        let scope = self.framegen_visit.as_ref().filter(|_| output_allowed)
            .map(|visit| (visit.key.launch, visit.since));
        self.last_refresh_start = Some(Instant::now());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let evidence = self.framegen_visit.as_ref().map(|visit| visit.counter).unwrap_or_default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let needs_fresh_output = self.framegen_visit.as_ref()
            .is_some_and(|visit| visit.output_sample_after.is_some());
        let task = frame.app._rt.spawn(async move {
            #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(unused_mut))]
            let Ok(mut snap) = tokio::task::spawn_blocking(move || collect_snapshot_blocking(isolated, playing, scope))
                .await else {
                    // Dropping the sender selects the explicit failure path.
                    // A fabricated default would claim there was no request.
                    drop(tx);
                    ctx.request_repaint();
                    return;
                };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !isolated && output_allowed {
                let report = scope.and_then(|(launch, since)|
                    snap.framegen.take_qam_readout(launch, since, std::time::SystemTime::now()));
                let previous_layer = previous_planes.and_then(|(_, _, plane_layer)| plane_layer);
                // A route edge can occur without a connector change or a
                // second increment sample. Probe before pairing either readback.
                if plan_framegen_planes(force_planes || needs_fresh_output,
                    last_planes_topology.as_ref(), previous_layer, &mut snap, evidence, report)
                {
                    let virtual_hint = matches!(snap.display.topology, DisplayTopology::Virtual);
                    let probe = crate::odin_sway::drm_probe::probe_live_planes_snapshot(virtual_hint).await;
                    snap.scanout = classify_live_planes_probe(&probe);
                    snap.plane_observed_at = Some(Instant::now());
                } else if let Some((prev, at, _)) = previous_planes {
                    snap.scanout = prev;
                    snap.plane_observed_at = at;
                }
            }
            if tx.send(snap).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
        self.lifecycle = Lifecycle::Refreshing;
    }

    pub(super) fn show<'rows>(
        &mut self,
        rows: &mut DrawerRows<'rows>,
        bp: &BigPicture,
        f: &Frame<'_>,
        live: LiveContext<'_>,
        after_battery: impl FnOnce(&mut DrawerRows<'rows>) -> bool,
    ) -> Option<FullBatterySource> {
        let now = Instant::now();
        let demo = f.app.demo;
        let isolated = std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");

        // Reject even a ready result from a previous launch of the same app.
        // Invalidation aborts the receiver before polling; old plane snapshots
        // cannot become evidence about a different game or the launcher.
        let wake = super::current_wake_epoch();
        if self.wake_epoch != wake {
            self.invalidate();
            self.wake_epoch = wake;
        }
        let state = &f.app.state;
        let owner = (state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
            && state.launch_epoch != 0 && !demo && !isolated
            && !matches!(state.link, client::Link::Reconnecting { .. }))
            .then_some((state.steam_id,state.launch_epoch));
        self.observe_readback_owner(owner);
        self.observe_playing(state.playing, state.playing_revision);
        let ctx = rows.ui.ctx().clone();
        let active = rows.active && rows.ui.is_visible() && rows.clip.intersect(rows.ui.clip_rect()).is_positive()
            && bp.active && !bp.chat_input_blocked && super::super::handoff::focused(&ctx)
            && !f.app.exiting && !ctx.will_discard();
        let playback = bp.playback;
        let diagnostic_allowed = !demo && !isolated;
        let live_launch = framegen_steam_launch(playback, state.playing, state.playing_revision)
            .filter(|_| diagnostic_allowed);
        let wall = std::time::SystemTime::now();
        let native = bp.in_game_normal_play();
        // A playing mirror is only a candidate, never a foreground receipt.
        // Require the focused native QAM's Configure and a matching producer
        // revision stamped after this visit before displaying runtime values.
        let visit = (active && native && super::native_qam_uncovered(bp, &ctx)
            && state.phase == client::state::Phase::LoggedIn
            && state.steam_id != 0 && state.launch_epoch != 0 && state.launching.is_none())
            .then(|| live_launch.zip(super::super::qam_visible_configure_generation(&ctx, true))).flatten()
            .map(|(launch, configure)| QamFrameGenKey {
                owner: state.steam_id, login_epoch: state.launch_epoch, launch,
                viewport: ctx.viewport_id(), configure, page: bp.page_focus_epoch,
            });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scaling_scope = (super::is_steam_skin(rows.ui.ctx())
            && state.phase == client::state::Phase::LoggedIn)
            .then_some(live_launch).flatten()
            .and_then(|(app, revision)| crate::odin_sway::game_scaling::Scope::new(
                state.steam_id, state.launch_epoch, app, revision));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scaling = visit.and(scaling_scope).map(crate::odin_sway::game_scaling::current_readback);
        if active {
            self.observe_framegen_visit(visit, ctx.cumulative_frame_nr(), wall);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.poll_with_native_output(scaling.map_or(QamOutputEvidence::Checking, qam_output_evidence), wall, now);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                self.observe_framegen_clock(now, wall);
                self.poll_pending(now);
            }
        } else {
            self.leave();
        }
        if demo {
            if self.snapshot.is_none() {
                self.snapshot = Some(TelemetrySnapshot {
                    compositor: detect_compositor_from_env(),
                    ..Default::default()
                });
            }
            self.lifecycle = Lifecycle::Ready;
        } else if active && self.should_start_refresh(now, demo, isolated) {
            self.start_refresh(f, ctx.clone(), isolated, false);
        }

        let snapshot_current = self.snapshot_is_current(now);
        let sampled = self.qam_framegen_report_at(std::time::SystemTime::now(), Instant::now());
        let report = sampled.map(|(report, _)| report);
        let framegen_expires = sampled.map(|(_, expires)| expires);
        let mut view = self.snapshot.clone().unwrap_or_else(|| TelemetrySnapshot {
            compositor: detect_compositor_from_env(),
            ..Default::default()
        });
        let steam_battery = qam_uses_system_battery(super::is_steam_skin(&ctx), view.compositor);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut native_full_source = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let accepted = if active && diagnostic_allowed {
                current_qam_system_battery().map(|(pack, remaining)| {
                    ctx.request_repaint_after(remaining);
                    pack.map(|(ticket, battery)| {
                        native_full_source = Some(ticket);
                        battery
                    })
                })
            } else {
                None
            };
            view.battery = if steam_battery {
                // Preserve the native Steam drawer's no-fallback sample gate.
                accepted.flatten().unwrap_or_default()
            } else {
                compatibility_qam_battery(accepted, bp.sys_status.battery_percent)
            };
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            view.battery = merge_sys_battery(view.battery, bp.sys_status.battery_percent, bp.sys_status.battery_charging);
        }
        #[cfg(target_os = "linux")]
        {
            view.decky = merge_decky(view.decky, live.decky);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Reusing a planes probe across cheap refreshes must not renew its age.
            // Fresh compositor feedback may still independently confirm a path.
            if view.scanout.observed_panel_direct().is_some()
                && !view.plane_observed_at.and_then(|at| now.checked_duration_since(at))
                    .is_some_and(|age| age <= REFRESH_INTERVAL + Duration::from_secs(2)) {
                view.scanout = DirectScanoutStatus::Unconfirmed;
            }
            let mut sway_scanout = None;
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
                    sway_scanout = Some(match sv {
                        crate::odin_sway::feedback::View::NoFrames => DirectScanoutStatus::NoRecentFrames,
                        crate::odin_sway::feedback::View::Virtual(n) => DirectScanoutStatus::Virtual(n),
                        crate::odin_sway::feedback::View::Incomplete => DirectScanoutStatus::Unconfirmed,
                        crate::odin_sway::feedback::View::Output { frames, confirmed } => {
                            scanout_from_counts(frames, confirmed)
                        }
                    });
                }
            }
            view.scanout = merge_scanout_status(view.scanout, sway_scanout, &view.display.topology);
            if let Some(report) = live.color_report {
                view.display = merge_hdr_capability(view.display, report.hdr_metadata_property);
            }
        }
        if matches!(view.display.topology, DisplayTopology::Virtual) && !view.scanout.is_virtual() {
            view.scanout = DirectScanoutStatus::VirtualOutput;
        }
        if self.output_sample_unproven() { view.scanout = DirectScanoutStatus::Unconfirmed; }
        let _ = &live;

        let battery_text = if steam_battery {
            format_battery_summary_for(&view.battery, true)
        } else {
            format_battery_summary(&view.battery)
        };
        let battery_eta_note = format_battery_eta_note(&view.battery);
        let display_text = format_display_summary(&view.display);
        let compositor_text = compositor_label(view.compositor);
        let scanout_text = format_scanout_summary(view.scanout);
        let timing = self.timing_sample(&view, now, active && diagnostic_allowed);
        self.publish_timing(&ctx,timing);
        {
            use super::super::perf_hud_layout::{publish_hud_observation, HudObservation};
            let direct = view.scanout.observed_panel_direct();
            let sample = self.framegen_visit.as_ref().zip(report)
                .map(|(visit, report)| HudObservation { launch: visit.key.launch,
                    native_mfps: report.native_mfps, output_mfps: report.output_mfps,
                    generated: report.generated_count, direct, upscale: report.upscale() });
            if let Some(sample) = sample {
                publish_hud_observation(&ctx, Some(sample));
                self.framegen_published = Some((ctx.clone(), ctx.viewport_id(), ctx.cumulative_frame_nr()));
            } else {
                self.revoke_framegen_publication();
            }
        }
        let decky_text = format_decky_summary(view.decky);
        let battery_source = if active && diagnostic_allowed && super::is_steam_skin(&ctx)
            && steam_battery_hero(&view.battery).shows_full() {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { native_full_source }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                if snapshot_current && self.snapshot.as_ref()
                    .is_some_and(|snap| steam_battery_hero(&snap.battery).shows_full())
                {
                    self.last_updated.map(FullBatterySource::Snapshot)
                } else {
                    None
                }
            }
        } else {
            None
        };
        if battery_source.is_none() { self.full_battery_hit = FullBatteryHit::default(); }
        let ((show_diagnostics, open_battery), hud_selection) = draw_with_current_hud_selection(&ctx, || {
            render_performance_heading(
                rows, &view.battery, &battery_text, battery_eta_note.as_deref(),
                battery_source.map(|source| (&mut self.full_battery_hit, source)), after_battery,
            )
        });
        let battery_request = battery_source.filter(|_| open_battery);
        // Keep the actual game's hint separate from scanout telemetry. The
        // drawer's saved boolean is a request, not a Wayland surface receipt.
        if super::is_steam_skin(rows.ui.ctx())
            && f.app.state.phase == client::state::Phase::LoggedIn
            && let Some((app, playing_revision)) = live_launch
        {
            use crate::overlay::TearingView;
            let context = client::perf_profile::NativePerfContext { owner: f.app.state.steam_id, app, playing_revision };
            let hint = match crate::overlay::wayland_tearing_view(rows.ui.ctx(), context, f.app.state.launch_epoch) {
                TearingView::EnableSent => t!("Enable hint sent to game surface"),
                TearingView::RestoreSent => t!("Restore hint sent to game surface"),
                TearingView::Pending => t!("Pending"),
                TearingView::Rejected => t!("Rejected"),
                TearingView::Unconfirmed => t!("Not confirmed"),
            };
            status_row(rows, "perf-wayland-tearing-hint", icons::MONITOR, t!("Wayland tearing hint"), hint, false);
        }
        if !show_diagnostics {
            if let Some(delay) = self.next_repaint_delay(Instant::now(), demo, isolated, active, framegen_expires) {
                rows.ui.ctx().request_repaint_after(delay);
            }
            return battery_request;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(value) = scaling
            .or_else(|| scaling_scope.map(crate::odin_sway::game_scaling::current_readback))
            .and_then(native_scaling_text)
        {
            let mode = format!("Sway · {}", t!("Scaling mode"));
            status_row(rows, "perf-native-game-scaling", icons::MONITOR, &mode, &value, false);
            let sample = native_diagnostic_sample(visit, owner, scaling_scope.zip(scaling));
            native_filter_status_row(rows, sample, i18n::language());
        }
        let pacing_text = format_frame_pacing_summary(hud_selection, &view);

        let projected = self.profile_readout.filter(|_| diagnostic_allowed
            && self.readback_owner.is_some() && snapshot_current);
        let source = projected.map(|(source, tier)| {
            let source = match source { ProfileSource::Global => t!("Global default"),
                ProfileSource::Override => t!("Per-game override"), ProfileSource::Restored => t!("Baseline restored") };
            format!("{source} · {}", tier.label())
        }).unwrap_or_else(|| {
            if diagnostic_allowed && self.readback_owner.is_some() {
                if let Some(phase) = self.profile_history.returning {
                    return phase.at(now).caption().to_owned();
                }
                if self.lifecycle == Lifecycle::Refreshing {
                    return t!("Waiting for a runtime receipt").to_owned();
                }
            }
            t!("Not confirmed").to_owned()
        });
        status_row(rows, "perf-applied-source", icons::SLIDERS, t!("Armada profile readback"), &source, false);
        // Battery-terminal flow or charge input alone cannot be promoted to a
        // whole-device wattage; the existing pack rules allow only a labeled estimate.
        let estimated = view.battery.pack_readout().system_power_watts
            .filter(|v| v.is_finite() && *v >= 0.0).map(|v| format!("{v:.1} W"))
            .unwrap_or_else(|| t!("Not measured").to_owned());
        status_row(rows, "perf-system-draw", icons::LIGHTNING, t!("System draw (estimate)"), &estimated, false);
        self.render_thermal_readback(rows, Instant::now());
        status_row(rows, "perf-display", icons::MONITOR, t!("Display mode"), &display_text, false);
        status_row(rows, "perf-compositor", icons::STACK, t!("Compositor"), compositor_text, false);
        status_row(rows, "perf-scanout", icons::EYE, t!("Direct scanout"), &scanout_text, false);
        status_row(rows, "perf-pacing", icons::CHART_BAR, t!("Frame pacing & telemetry"), &pacing_text, false);
        let session_status = session_framegen_readout(
            self.snapshot.as_ref().filter(|_| diagnostic_allowed && snapshot_current).map(|snap| &snap.framegen),
            view.scanout,
        );
        status_row(rows, "perf-framegen", icons::SPARKLE, framegen_request_row_label(), &session_status, false);
        status_row(rows, "perf-decky", icons::PUZZLE, t!("Decky plugins"), &decky_text, false);
        let measured = playback_framegen_readout(
            playback, diagnostic_allowed, report, view.scanout, super::is_steam_skin(rows.ui.ctx()),
        );
        if live_launch.is_some() {
            let preference = self.framegen_visit.as_ref().and_then(|visit|
                PipelinePreferenceScope::new(visit.key.owner,visit.key.login_epoch,visit.key.launch.0,
                    visit.key.launch.1,visit.key.viewport,visit.key.configure))
                .and_then(|scope|current_pipeline_preference(&ctx,scope,now))
                .and_then(|r|r.intent);
            let request = preference.map(|intent|intent.saved_label())
                .unwrap_or_else(||t!("Not confirmed").to_owned());
            status_row(rows, "perf-game-pipeline", icons::SLIDERS, t!("Per-game pipeline request"), &request, false);
            status_row(rows, "perf-fg-effective", icons::SPARKLE, framegen_row_label(), measured.as_ref(), false);
            // Validation of a saved option is not a receipt of launch failure.
            if preference.is_some_and(|intent|intent.rejected_conflict) {
                rows.note(t!("Conflicting flags"));
            } else if preference.is_some_and(|intent|intent.overlap()) {
                rows.note(t!("LSFG-VK and Vela are both requested. The live counters do not identify which pipeline produced a frame."));
            }
            // Output FPS is the layer's report, not a multiplier, native FPS,
            // panel Hz, or a requirement for a positive generation counter.
            let [native, output, count] = layer_readouts(report);
            status_row(rows, "perf-native-fps", icons::CHART_BAR, t!("Native FPS"), &native, false);
            status_row(rows, "perf-output-fps", icons::CHART_BAR, t!("Output FPS"), &output, false);
            status_row(rows, "perf-generated-frames", icons::SPARKLE, t!("Generated frames"), &count, false);
            let upscale = report.map(|r| r.upscale()).unwrap_or_default().text(i18n::language(), t!("Not measured"));
            status_row(rows, "perf-measured-sgsr", icons::MONITOR, "SGSR", &upscale, false);
            #[cfg(target_os = "linux")]
            {
                use client::odin_turnip::Mode;
                let (configured, warning) = if snapshot_current {
                    view.turnip_config.unwrap_or((None, false))
                } else { (None,false) };
                let label = match configured {
                    Some(Mode::Auto) => t!("Auto"), Some(Mode::Sysmem) => "sysmem",
                    Some(Mode::Gmem) => "gmem", None => t!("Not confirmed"),
                };
                let title = format!("Turnip (Armada TU_DEBUG) · {}", t!("Read only"));
                // This reads a saved setting, not the driver's current render path.
                // The child-launch sanitizer strips inherited noubwc. Explicit
                // game overrides are intentionally left alone.
                let value = if warning { format!("{label} · TU_DEBUG (−noubwc)") } else { label.to_owned() };
                status_row(rows, "perf-turnip-config", icons::SLIDERS, &title, &value, warning);
            }
            if snapshot_current && let Some(inventory) = format_inventory(&view.framegen) {
                rows.note(&inventory);
            }
            if snapshot_current && matches!(view.framegen.state, super::framegen_status::FrameGenState::Unavailable) {
                rows.note(t!("LSFG layer unavailable. Auto-HDR settings have not been changed."));
            }
        } else {
            status_row(rows, "perf-fg-effective", icons::SPARKLE, framegen_row_label(), measured.as_ref(), false);
        }

        let refresh_badge = if self.lifecycle == Lifecycle::Refreshing {
            t!("Reading telemetry…")
        } else {
            t!("Read only")
        };
        if qa_button(
            rows,
            qa_id("perf-status-refresh"),
            icons::REFRESH,
            t!("Refresh telemetry"),
            refresh_badge,
            false,
        ) && active
            && !demo && !isolated
            && self.pending.is_none()
        {
            self.start_refresh(f, ctx.clone(), isolated, true);
            rows.ui.ctx().request_repaint();
        }
        rows.note(t!("Read-only hardware status. Power and NPU settings are not modified."));
        rows.separator();

        if let Some(delay) = self.next_repaint_delay(Instant::now(), demo, isolated, active, framegen_expires) {
            rows.ui.ctx().request_repaint_after(delay);
        }
        battery_request
    }
}

#[test]
fn w41_hud_selection_reads_only_this_profile_draw_and_does_not_guess_off() {
    use PerfOverlayLevel::*;
    let ctx = egui::Context::default();
    let id = egui::Id::unique("aurora_perf_overlay_level");
    for (expanded, current) in [
        (true, Some(FpsOnly)), (true, Some(HorizontalBar)), (true, Some(FullVertical)),
        (false, Some(DetailVertical)), (true, None), (true, Some(Off)),
        (true, None), (true, Some(FpsOnly)),
    ] {
        ctx.data_mut(|d| d.insert_temp(id, FullVertical));
        let (actual_expanded, selected) = draw_with_current_hud_selection(&ctx, || {
            assert!(ctx.data(|d| d.get_temp::<PerfOverlayLevel>(id)).is_none());
            if let Some(level) = current {
                ctx.data_mut(|d| d.insert_temp(id, level));
            }
            expanded
        });
        assert_eq!((actual_expanded, selected), (expanded, current));
        assert!(ctx.data(|d| d.get_temp::<PerfOverlayLevel>(id)).is_none());
        let summary = format_frame_pacing_summary(selected, &TelemetrySnapshot::default());
        if let Some(level) = current {
            assert!(summary.contains(level.label(HudLocale::current())));
            assert!(summary.starts_with(t!("Selected")));
        } else {
            assert_eq!(summary, t!("Not confirmed"));
        }
    }
}

#[test]
fn m56n_qam_level_does_not_revive_retired_game_or_replace_live_view() {
    use super::super::perf_hud_layout::{
        HudCorner, paint_perf_hud_for_managed_game_avoiding_menu, paint_qam_layout_preview,
    };
    use super::super::level_hud::publish_native_passive_text_factor;
    use egui::{Color32, Context, RawInput, Rect, Sense, ViewportId, vec2, pos2};
    let origin=Instant::now();
    let wall=std::time::UNIX_EPOCH+Duration::from_secs(100);
    let a=QamFrameGenKey{owner:11,login_epoch:7,launch:(42,8),viewport:ViewportId::ROOT,configure:5,page:3};
    let b=QamFrameGenKey{launch:(43,10),..a};
    let timing_key=egui::Id::unique(super::framegen_status::TIMING_SAMPLE_KEY);
    let selected_key=egui::Id::unique("aurora_perf_overlay_level");
    let control=egui::Id::unique("m56n-foreground-control");
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(1280.,720.));
    let menu=Rect::from_min_size(pos2(0.,0.),vec2(460.,320.));
    let preview=Rect::from_min_size(pos2(35.,120.),vec2(405.,190.));
    for level in PerfOverlayLevel::ALL {
        let ctx=Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut panel=Panel::default();
        panel.observe_readback_owner(Some((a.owner,a.login_epoch)));
        panel.observe_playing_at(Some(a.launch.0),a.launch.1,origin,wall);
        panel.observe_framegen_visit(Some(a),1,wall);
        for phase in 0..5 {
            let at=origin+Duration::from_secs(phase*5);
            let clock=wall+Duration::from_secs(phase*5);
            match phase {
                0 => {
                    panel.snapshot=Some(TelemetrySnapshot{
                        thermals:ThermalTelemetry{cpu_tenths_c:Some(645),gpu_tenths_c:Some(612)},
                        thermal_observed_at:Some(at),
                        display:DisplayTelemetry{topology:DisplayTopology::Internal{refresh_mhz:Some(120_000)},..Default::default()},
                        ..Default::default()
                    });
                    panel.last_updated=Some(at);
                }
                1 => {
                    // A new non-thermal subsystem receipt cannot make the old heat measurement current.
                    panel.last_updated=Some(at);
                }
                2 => {
                    panel.observe_playing_at(None,a.launch.1+1,at,clock);
                    assert!(panel.snapshot.is_none()&&panel.last_updated.is_none());
                    assert!(ctx.data(|d|d.get_temp::<TimingSample>(timing_key)).is_none());
                }
                3 => {
                    panel.observe_playing_at(Some(b.launch.0),b.launch.1,at,clock);
                    panel.observe_framegen_visit(Some(b),4,clock);
                    panel.snapshot=Some(TelemetrySnapshot::default());
                    panel.last_updated=Some(at);
                }
                _ => {
                    panel.snapshot=Some(TelemetrySnapshot{
                        thermals:ThermalTelemetry{cpu_tenths_c:Some(713),gpu_tenths_c:None},
                        thermal_observed_at:Some(at),..Default::default()
                    });
                    panel.last_updated=Some(at);
                }
            }
            let mut view=panel.snapshot.clone().unwrap_or_default();
            view.thermals=panel.thermal_readback_at(at).map(|(t,_)|t).unwrap_or_default();
            let timing=panel.timing_sample(&view,at,true);
            panel.publish_timing(&ctx,timing);
            match phase {
                0|1=>assert_eq!(timing.unwrap().app,Some(a.launch.0)),
                2=>assert!(timing.is_none()),
                _=>{let t=timing.unwrap();assert_eq!((t.app,t.revision,t.refresh_mhz),(Some(b.launch.0),b.launch.1,None));}
            }
            let main=if phase==0 {build_perf_hud_snapshot(&view,Some(60.),Some(120.),Some(16.7))}
                else {build_perf_hud_snapshot(&view,None,None,None)};
            if phase!=0 {
                assert!(main.sanitized_native_fps().is_none()&&main.sanitized_framegen_fps().is_none());
                assert!(main.sanitized_frametime_ms().is_none()&&main.frametime_history.is_empty());
                assert_eq!((main.cpu_temp_c,main.gpu_temp_c),(if phase==4{Some(71.3)}else{None},None));
            }
            let mut output=ctx.run_ui(RawInput{screen_rect:Some(screen),focused:true,time:Some(phase as f64+1.),..Default::default()},|ui|{
                publish_native_passive_text_factor(ui.ctx(),1.25);
                let button=ui.interact(Rect::from_min_size(pos2(20.,20.),vec2(300.,50.)),control,Sense::click());
                button.request_focus();
                ui.painter().rect_filled(button.rect,0.,Color32::WHITE);
                // A retired selection receipt is cleared; the current profile draw
                // alone may publish a real level. No publisher is not Off.
                ctx.data_mut(|d|d.insert_temp(selected_key,PerfOverlayLevel::FullVertical));
                let (expanded,current)=draw_with_current_hud_selection(&ctx,||{
                    if phase!=2{ctx.data_mut(|d|d.insert_temp(selected_key,level));}
                    true
                });
                assert!(expanded);
                assert_eq!(current,if phase==2{None}else{Some(level)});
                let layout=paint_qam_layout_preview(ui.painter(),preview,level,1.,HudLocale::En);
                assert_eq!(layout.is_some(),level.is_visible());
                if let Some(preview)=layout {
                    let text=preview.rows.iter().map(|r|r.joined()).collect::<Vec<_>>().join(" ");
                    assert!(!text.contains("65°C")&&!text.contains("61°C")&&!text.contains("71°C")&&!text.contains("16.7"));
                }
                let layout=paint_perf_hud_for_managed_game_avoiding_menu(&ctx,current.unwrap_or(PerfOverlayLevel::Off),
                    &main,HudCorner::TopLeft,if phase<=1{a.launch}else{b.launch},[Some(menu),None]);
                assert_eq!(layout.is_some(),phase!=2&&level.is_visible());
                if let Some(layout)=layout {
                    assert!(!layout.panel_rect.intersects(menu),"interactive view must retain paint and hit area");
                    assert!(screen.contains_rect(layout.panel_rect));
                    let rows=layout.rows.iter().map(|r|r.joined()).collect::<Vec<_>>().join(" ");
                    if phase!=0 {
                        assert!(!rows.contains("16.7")&&!rows.contains("65°C")&&!rows.contains("61°C"),"{rows}");
                        assert!(rows.contains("--"),"{rows}");
                        assert!(layout.sparkline_rect.is_none(),"unknown FPS must not invent a plot");
                    }
                    if level>=PerfOverlayLevel::HorizontalBar&&phase==4{assert!(rows.contains("71°C"),"{rows}");}
                }
                assert!(ctx.memory(|m|m.has_focus(control)),"passive HUD cannot replace foreground focus");
            });
            textures.finish(&mut output);
            assert!(ctx.memory(|m|m.has_focus(control)));
        }
    }
}


/// Consume only the profile value written by this heading's current draw.
fn draw_with_current_hud_selection<R>(ctx: &egui::Context, draw: impl FnOnce() -> R)
    -> (R, Option<PerfOverlayLevel>)
{
    // Loading/hidden profile rows return without publishing. The old temp
    // survives drawer close and can otherwise be mistaken for the new game.
    let id = egui::Id::unique("aurora_perf_overlay_level");
    ctx.data_mut(|d| d.remove::<PerfOverlayLevel>(id));
    let shown = draw();
    let selected = ctx.data_mut(|d| {
        let value = d.get_temp::<PerfOverlayLevel>(id);
        d.remove::<PerfOverlayLevel>(id);
        value
    });
    (shown, selected)
}

/// The native battery ETA is measured data, not an optional four-line
/// description. Preserve the full directional value at the user's scale,
/// then reserve the actual text/ink height before the next HUD control.
fn render_native_battery_eta(rows: &mut DrawerRows<'_>, text: &str) {
    let s = rows.s;
    let font = w::font(17.5 * s);
    let width = (rows.span.span() - 8.0 * s).max(1.0);
    let ink = rows.theme.text_dim;
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let painter = rows.ui.painter().with_clip_rect(clip);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), ink, width);
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    // Keep ordinary word wrapping unless an unbroken piece is too wide.
    job.wrap.break_anywhere = text.split_whitespace().any(|word|
        paint::text_width(&painter, word, font.clone()) > width);
    let galley = painter.layout_job(job);
    // Both the logical line box and actual ink contribute to the flow.
    let bounds = galley.rect.union(galley.mesh_bounds);
    let origin = pos2(rows.span.min + 4.0 * s, rows.y) - bounds.min.to_vec2();
    let bottom = origin.y + bounds.bottom();
    paint::line_galley(&painter, origin + galley.rect.min.to_vec2(),
        Align2::LEFT_TOP, text, galley, ink);
    rows.y = bottom + 16.0 * s;
}

fn render_performance_heading<'rows>(
    rows: &mut DrawerRows<'rows>,
    battery: &BatteryTelemetry,
    battery_text: &str,
    eta_note: Option<&str>,
    battery_input: Option<(&mut FullBatteryHit, FullBatterySource)>,
    after_battery: impl FnOnce(&mut DrawerRows<'rows>) -> bool,
) -> (bool, bool) {
    let steam_hero = super::is_steam_skin(rows.ui.ctx());
    let battery_warn = battery.fault || battery.percent.is_some_and(|p| p <= 15);
    let open = if steam_hero {
        render_battery_hero(rows, battery, battery_text, battery_input)
    } else {
        qa_caption(rows, t!("Performance & Display"));
        status_row(rows, "perf-battery", icons::LIGHTNING, t!("Battery"), battery_text, battery_warn);
        false
    };
    if let Some(note) = eta_note {
        if steam_hero {
            render_native_battery_eta(rows, note);
        } else {
            rows.note(note);
        }
    }
    if steam_hero {
        // Keep the launcher/game profile controls in the first screen,
        // without deleting any read-only diagnostics or polling twice.
        let show = after_battery(rows);
        if show { qa_caption(rows, t!("Performance & Display")); }
        return (show, open);
    }
    (true, false)
}


#[cfg(test)]
#[test]
fn w19_qam_steam_battery_controls_then_telemetry_and_default_keeps_its_order() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect};

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let viewport = Rect::from_min_max(pos2(1350.0, 197.6), pos2(1920.0, 1020.2));
    let battery = BatteryTelemetry {
        percent: Some(100), state: ChargeState::Full,
        power_mw: Some(4200), temp_tenths_c: Some(350), ..Default::default()
    };
    let battery_text = format_battery_summary(&battery);
    let power = "4.2\u{00a0}W";
    let temperature = "35.0\u{00a0}\u{00b0}C";
    assert!(battery_text.contains(power) && battery_text.contains(temperature), "real hover diagnostic fixture");
    fn painted(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(needle),
            egui::Shape::Vec(children) => children.iter().any(|child| painted(child, needle)),
            _ => false,
        }
    }
    let thermal = ThermalTelemetry { cpu_tenths_c: Some(483), gpu_tenths_c: Some(524) };
    let labels = [t!("Off"), "1", "2", "3", "4"];
    let title = t!("Performance overlay level");
    for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        let mut focus = Focus::default();
        let theme = ui::Theme::daylight();
        let mut profile_calls = 0;
        let mut draws = 0;
        let sampled = FullBatterySource::Snapshot(Instant::now());
        let mut battery_proof = FullBatteryHit::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                draws += 1;
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: viewport,
                    span: Rangef::new(1380.4, 1889.6), y: 224.51, s: 1.495, active: true,
                    place: Place::Page, open_style: true,
                };
                render_performance_heading(&mut rows, &battery, &battery_text, None,
                    (skin == ActiveSkin::SteamGameMode).then_some((&mut battery_proof, sampled)), |rows| {
                    profile_calls += 1;
                    let change = super::perf_profile::profile_notch_slider(
                        rows, super::Step { item: None, delta: 0 },
                        super::perf_profile::ProfileNotch::OverlayLevel,
                        title, "2", 5, 2, Some(&labels),
                    );
                    assert_eq!(change, None, "layout-only fixture has no edit intent");
                    true
                });
                render_thermals(&mut rows, &thermal);
            },
        );
        textures.finish(&mut out);
        let y = |name: &str| ctx.read_response(qa_id(name)).map(|r| r.interact_rect.top());
        let battery_y = y("perf-battery").expect("existing battery focus ID");
        let thermal_y = y("perf-thermals").expect("retained telemetry focus ID");
        assert!(battery_y < thermal_y);

        if skin == ActiveSkin::SteamGameMode {
            assert_eq!(profile_calls, draws, "real profile callback appears once per pass");
            // The actual host receives diagnostic text for its hover response,
            // but the idle Steam primary painter must never emit it.
            assert!(out.shapes.iter().any(|s| painted(
                &s.shape, &super::super::steam_ui::qam::performance::battery_full_label(),
            )));
            assert!(!out.shapes.iter().any(|s| painted(&s.shape, power) || painted(&s.shape, temperature)));
            let hud_y = y("perf-profile-overlay").expect("existing steppable overlay focus ID");
            assert!(battery_y < hud_y && hud_y < thermal_y);
            assert!((hud_y - (224.51 + 76.0 * 1.495)).abs() < 0.01);
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
                if text.galley.text() == title)));
        } else {
            assert_eq!(profile_calls, 0, "legacy profile is still rendered later by the host");
            assert!(y("perf-profile-overlay").is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn m29j_compat_qam_renders_only_current_directional_battery_eta() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect};

    fn contains(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(needle),
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| contains(s, needle)),
            _ => false,
        }
    }

    let old = BatteryTelemetry { percent: Some(40), state: ChargeState::Discharging,
        remaining_secs: Some(2280), ..Default::default() };
    let charging = BatteryTelemetry { percent: Some(56), state: ChargeState::Charging,
        remaining_secs: Some(1140), ..Default::default() };
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let mut focus = Focus::default();
    let theme = ui::Theme::daylight();
    let ctx = egui::Context::default();
    let mut textures=crate::test_textures::FrameTextures::default();
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
    let remaining = t!("Estimated battery remaining: {eta}", eta = "38m");
    let to_full = t!("Estimated charging time: {eta}", eta = "19m");
    let wrong = t!("{time} left", time = "19m");
    for (ticket, percent, note) in [
        (Some(Some(old)), "40%", Some(remaining.as_str())),
        (Some(Some(charging)), "56%", Some(to_full.as_str())),
        (Some(Some(BatteryTelemetry { remaining_secs: None, ..charging })), "56%", None),
        (Some(Some(BatteryTelemetry { state: ChargeState::Unknown, ..charging })), "56%", None),
        (Some(Some(BatteryTelemetry { state: ChargeState::NotCharging, ..charging })), "56%", None),
        (None, "70%", None),
        (Some(None), t!("Unavailable"), None),
    ] {
        let battery = compatibility_qam_battery(ticket, Some(70));
        let summary = format_battery_summary(&battery);
        let eta_note = format_battery_eta_note(&battery);
        assert!(!summary.contains(&wrong), "{summary}");
        if note.is_none() {
            assert!(!summary.contains("19m") && !summary.contains("38m"), "{summary}");
        }
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                span: Rangef::new(80.0, 630.0), y: 98.0, s: 1.35, active: true,
                place: Place::Page, open_style: true };
            render_performance_heading(&mut rows, &battery, &summary, eta_note.as_deref(), None,
                |_| panic!("compatibility drawer does not use native heading callback"));
        });
        textures.with_frame(&mut out, |_, out| {
            let paints = |needle: &str| out.shapes.iter().any(|s| contains(&s.shape, needle));
            assert!(paints(percent), "expected {percent} for {summary}");
            assert_eq!(paints(&remaining), note == Some(remaining.as_str()));
            assert_eq!(paints(&to_full), note == Some(to_full.as_str()));
            assert!(!paints(&wrong));
        });
    }
}

#[cfg(test)]
#[test]
fn w52_native_battery_eta_and_hud_slider_keep_distinct_bounds_at_user_scales() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect};
    use super::super::steam_ui::qam::panel_paint::qam_calibrated_scale;
    use super::super::steam_ui::qam::performance::{hud_overlay_row_height, paint_hud_overlay_slider};
    use super::super::steam_skin_panels::QAM_CONTENT_PAD_X;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let span = Rangef::new(1370.0, 1820.0);
    let viewport = Rect::from_min_max(pos2(1340.0, 50.0), pos2(1840.0, 930.0));
    let battery = BatteryTelemetry {
        percent: Some(6), state: ChargeState::Discharging,
        remaining_secs: Some(1440), ..Default::default()
    };
    let detail = format_battery_summary_for(&battery, true);
    let live_eta = format_battery_eta_note(&battery).expect("directional sample");
    for (dpr, text_pct, note, title) in [
        (1.0, 100, live_eta.as_str(), t!("Performance overlay level")),
        (1.25, 125, "Autonomie estimée de la batterie restante : 24 minutes", "Niveau de l'overlay de performances"),
        (1.42, 100, "预计剩余电量的使用时间：24 分钟", "性能叠加界面等级"),
        (1.5, 150, "Приблизительное оставшееся время работы от аккумулятора: 24 минуты", "Уровень оверлея производительности"),
    ] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let s = qam_calibrated_scale(screen, dpr, dpr, text_pct, false);
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
        let mut rail = Rect::NOTHING;
        let mut battery_bounds = Rect::NOTHING;
        let mut out = ctx.run_ui(raw, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: viewport,
                span, y: 100.0, s, active: true, place: Place::Page, open_style: true,
            };
            // This 6% discharging hero is now an explicitly passive view, not
            // a no-op focus target. Retain the same painted row bounds.
            battery_bounds = Rect::from_min_size(pos2(rows.span.min, rows.y),
                vec2(rows.span.span(), NATIVE_BATTERY_ROW_HEIGHT * rows.s));
            render_performance_heading(&mut rows, &battery, &detail, Some(note), None, |rows| {
                // The native live host uses the measured HUD row and returned
                // rail, not the old generic notch fixture's fixed height.
                // Exercise exactly those production geometry primitives;
                // this layout-only fixture never supplies an edit gate.
                let labels = [t!("Off"), "1", "2", "3", "4"];
                let item = qa_id("perf-profile-overlay");
                let width = rows.span.span() + 2.0 * QAM_CONTENT_PAD_X * rows.s;
                let height = hud_overlay_row_height(rows.ui.painter(), width, rows.s, title);
                let field = super::steam_qam_field_rect(rows, height);
                let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
                rows.focus.mark_steppable(item);
                let hit = rows.focus.item(rows.ui, item, field, clip, rows.place);
                assert!(!hit.activated, "layout-only fixture has no edit intent");
                rail = paint_hud_overlay_slider(&rows.ui.painter().with_clip_rect(clip),
                    field, title, "2", 0.5, &labels, hit.focused, rows.s, None);
                false
            });
        });
        textures.finish(&mut out);
        let rect = |key| ctx.read_response(qa_id(key)).expect(key).interact_rect;
        assert!(ctx.read_response(qa_id("perf-battery")).is_none(),
            "a discharging battery must not steal focus or register a click");
        assert!(battery_bounds.is_positive() && viewport.contains_rect(battery_bounds));
        let hud_hit = rect("perf-profile-overlay");
        let eta = out.shapes.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Text(text) if text.galley.text() == note => Some((entry.clip_rect, text)),
            _ => None,
        }).expect("actual wrapped ETA galley");
        let eta_bounds = eta.1.galley.mesh_bounds.translate(eta.1.pos.to_vec2());
        assert!(!eta.1.galley.elided, "elided ETA: {dpr} {note}");
        assert!(viewport.contains_rect(eta_bounds) && eta.0.contains_rect(eta_bounds),
            "clipped ETA: {dpr} {eta_bounds:?} {note}");
        assert!(battery_bounds.bottom() <= eta_bounds.top() && eta_bounds.bottom() < hud_hit.top(),
            "energy line overlaps battery or HUD hit: {dpr} {note}");
        let hud_title = out.shapes.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Text(text) if text.galley.text() == title => Some(text),
            _ => None,
        }).expect("actual native HUD title");
        let title_bounds = hud_title.galley.mesh_bounds.translate(hud_title.pos.to_vec2());
        assert!(!hud_title.galley.elided && viewport.contains_rect(title_bounds));
        assert!(rail.is_positive() && viewport.contains_rect(rail) && hud_hit.contains_rect(rail),
            "native rail lost its complete hit geometry: {dpr} {rail:?}");
        assert!(eta_bounds.bottom() < title_bounds.top() && title_bounds.bottom() < rail.top(),
            "battery ETA, native HUD title and rail must remain separate: {dpr}");
        assert!(out.shapes.iter().any(|entry| matches!(&entry.shape, egui::Shape::Text(text)
            if text.galley.text() == "6%" && battery_bounds.contains_rect(
                text.galley.mesh_bounds.translate(text.pos.to_vec2())))));
    }
}

#[cfg(test)]
#[test]
fn w52_native_battery_eta_narrow_200_percent_keeps_every_line_and_reserves_ink() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect};
    use super::super::steam_ui::qam::panel_paint::qam_calibrated_scale;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let span = Rangef::new(1320.0, 1630.0);
    let viewport = Rect::from_min_max(pos2(1300.0, 50.0), pos2(1650.0, 1030.0));
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let s = qam_calibrated_scale(screen, 1.5, 1.5, 200, false);
    let note = "Приблизительное оставшееся время работы от аккумулятора: 24 минуты";
    let theme = ui::Theme::daylight();
    let mut focus = Focus::default();
    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
    let mut following = Rect::NOTHING;
    let mut out = ctx.run_ui(raw, |ui| {
        focus.begin(ui, None, false);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus, clip: viewport, span,
            y: 100.0, s, active: true, place: Place::Page, open_style: true,
        };
        let lane = rows.span.span() - 8.0 * s;
        let word = note.split_whitespace().next().unwrap();
        assert!(paint::text_width(rows.ui.painter(), word, w::font(17.5 * s)) > lane,
            "fixture must exercise oversized-word wrapping");
        render_native_battery_eta(&mut rows, note);
        following = rows.next_rect(1.0);
    });
    textures.finish(&mut out);
    let (clip, text) = out.shapes.iter().find_map(|entry| match &entry.shape {
        egui::Shape::Text(text) if text.galley.text() == note => Some((entry.clip_rect, text)),
        _ => None,
    }).expect("complete native battery ETA");
    let bounds = text.galley.mesh_bounds.translate(text.pos.to_vec2());
    assert!(text.galley.rows.len() > 4 && !text.galley.elided,
        "native ETA must retain all lines beyond the old four-line ceiling");
    assert!(viewport.contains_rect(bounds) && clip.contains_rect(bounds));
    assert!(bounds.bottom() + 16.0 * s <= following.top() + 0.01,
        "following row starts only after all ETA ink plus the existing gap");
}

const NATIVE_BATTERY_ROW_HEIGHT: f32 = 66.0;

fn render_battery_hero(
    rows: &mut DrawerRows<'_>, battery: &BatteryTelemetry, detail: &str,
    battery_input: Option<(&mut FullBatteryHit, FullBatterySource)>,
) -> bool {
    use super::super::steam_skin_panels::{QAM_CONTENT_PAD_X, paint_qam_focused_surface};
    use super::super::steam_ui::qam::performance::draw_battery_hero;
    let rect = rows.next_rect(NATIVE_BATTERY_ROW_HEIGHT);
    let ancestor = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let model = steam_battery_hero(battery);
    // The native full-battery button spans the field but its icon/text keep
    // the existing content inset. Clamp decorative horizontal bleed to the
    // actual pane; partial vertical geometry is never an actionable button.
    let bleed = QAM_CONTENT_PAD_X * rows.s;
    let field = egui::Rect::from_min_max(
        pos2((rect.left() - bleed).max(ancestor.left()), rect.top()),
        pos2((rect.right() + bleed).min(ancestor.right()), rect.bottom()),
    );
    // The official row is focusable only when it has a real detail action.
    // Full is supported by our scoped readback. Slow-charger status has no
    // trustworthy provider here, so do not invent an action for it (or for
    // 100%, missing, faulted, discharging, or stale readings).
    let action = battery_input.is_some() && model.shows_full()
        && field.is_finite() && field.is_positive();
    let can_open = action && rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
        && !rows.ui.ctx().will_discard() && ancestor.contains_rect(field)
        && rect.is_finite() && rect.is_positive() && field.contains_rect(rect);
    if !action {
        if let Some((proof, _)) = battery_input { *proof = FullBatteryHit::default(); }
        // Preserve the passive measured hover information without supplying
        // a clickable or gamepad-focusable no-op row.
        let visible = rect.intersect(ancestor);
        if rows.active && rows.ui.is_visible() && visible.is_positive() {
            let _ = rows.ui.interact(visible, qa_id("perf-battery").with("passive-hover"),
                egui::Sense::hover()).on_hover_text(detail);
        }
        draw_battery_hero(rows.ui, rect, rows.clip, rows.s, false, &model);
        return false;
    }
    let hit = rows.focus.item(rows.ui, qa_id("perf-battery"), field,
        if can_open { ancestor } else { egui::Rect::NOTHING }, rows.place);
    let pointer_click = hit.response.as_ref().is_some_and(|response| response.clicked());
    if let Some(response) = hit.response {
        let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(detail);
    }
    if hit.focused && field.intersect(ancestor).is_positive() {
        paint_qam_focused_surface(&rows.ui.painter().with_clip_rect(ancestor), field,
            egui::CornerRadius::ZERO, rows.s);
    }
    draw_battery_hero(rows.ui, rect, rows.clip, rows.s, false, &model);
    let Some((proof, source)) = battery_input else { return false; };
    // Focus still owns actual activation. The same presented full-width
    // target is used for touch admission, and a state change retires it.
    let (fresh_down, held) = rows.ui.input(|input| {
        let fresh_down = input.events.iter().any(|event| matches!(event,
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. }
            if field.contains(*pos)));
        (fresh_down, input.pointer.primary_down())
    });
    let ctx = rows.ui.ctx();
    proof.admit(can_open.then_some(FullBatteryHitKey { source, viewport: ctx.viewport_id(), rect: field }),
        ctx.cumulative_frame_nr(), fresh_down, held, pointer_click, hit.activated)
}

#[cfg(test)]
#[test]
fn w52_native_battery_view_focus_and_touch_follow_the_full_width_action() {
    let at=Instant::now();
    check_full_battery_hero(FullBatterySource::Snapshot(at),
        FullBatterySource::Snapshot(at+Duration::from_millis(10)));
}

#[cfg(test)]
fn check_full_battery_hero(source: FullBatterySource, next_source: FullBatterySource) {
    use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
    use crate::bigpicture::steam_skin_panels::QAM_CONTENT_PAD_X;
    use egui::{Event, Id, Modifiers, PointerButton, Rangef, Rect};

    let panel = Rect::from_min_max(pos2(1350.0, 50.0), pos2(1920.0, 950.0));
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let full = BatteryTelemetry { percent: Some(100), state: ChargeState::Full,
        ac: Some(true), ..Default::default() };
    let charging = BatteryTelemetry { state: ChargeState::Charging, ..full.clone() };
    let fault = BatteryTelemetry { fault: true, ..full.clone() };
    let low = BatteryTelemetry { percent: Some(6), state: ChargeState::Discharging,
        ..Default::default() };
    let hero = qa_id("perf-battery");
    let hud = qa_id("perf-profile-overlay");

    // Each fixture exercises the actual painter and focus registration.
    // Container gutters must be part of the real button in every scale.
    for s in [1.0, 1.42, 2.13, 2.84] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        let mut proof = FullBatteryHit::default();
        let mut tick = 0_u64;
        let inset = QAM_CONTENT_PAD_X * s;
        let span = Rangef::new(panel.left() + inset, panel.right() - inset);
        let row = Rect::from_min_size(pos2(span.min, 100.0), vec2(span.span(), NATIVE_BATTERY_ROW_HEIGHT * s));
        let full_field = Rect::from_min_max(pos2(panel.left(), row.top()), pos2(panel.right(), row.bottom()));
        let label = super::super::steam_ui::qam::performance::battery_full_label();
        let gutter = pos2(panel.left() + 2.0, full_field.center().y);
        assert!(!row.contains(gutter) && full_field.contains(gutter));

        let mut frame = |battery: &BatteryTelemetry, source: Option<FullBatterySource>,
            clip: Rect, press: bool, events: Vec<Event>, focus_hero: bool| {
            tick += 1;
            let mut result = (false, false, false, None);
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(tick as f64 * 0.05), events, ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
            let mut out = ctx.run_ui(raw, |ui| {
                if focus_hero { focus.current = Some(hero); }
                focus.begin(ui, None, press);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span, y: 100.0, s,
                    active: true, place: Place::Page, open_style: true,
                };
                let text = format_battery_summary_for(battery, true);
                let open = render_battery_hero(&mut rows, battery, &text,
                    source.map(|source| (&mut proof, source)));
                let next = rows.next_rect(40.0);
                let hud_hit = rows.focus.item(rows.ui, hud, next, clip, rows.place);
                let registered = rows.focus.exists(hero);
                rows.focus.end(&[hero, hud], hud);
                result = (open, registered, hud_hit.activated, rows.focus.current);
            });
            textures.with_frame(&mut out, |_, out| {
            if result.1 && clip == panel {
                let actual = ctx.read_response(hero).expect("actionable native hero").interact_rect;
                assert!((actual.left() - full_field.left()).abs() < 0.01
                    && (actual.right() - full_field.right()).abs() < 0.01
                    && (actual.top() - full_field.top()).abs() < 0.01
                    && (actual.bottom() - full_field.bottom()).abs() < 0.01,
                    "real native detail hit is the full field at scale {s}: {actual:?}");
                let value = out.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some((entry.clip_rect, text)),
                    _ => None,
                }).expect("complete full-battery label");
                let ink = value.1.galley.mesh_bounds.translate(value.1.pos.to_vec2());
                assert!(!value.1.galley.elided && row.contains_rect(ink)
                    && value.0.contains_rect(ink), "scaled full label at {s}");
            }
            });
            result
        };
        let tap = |pressed| vec![Event::PointerMoved(gutter),
            Event::PointerButton { pos: gutter, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE }];

        // A fresh visible gamepad selection opens the real full-battery
        // route; merely presenting or moving focus does not.
        assert_eq!(frame(&full, Some(source), panel, false, vec![], false), (false, true, false, Some(hero)));
        assert_eq!(frame(&full, Some(source), panel, true, vec![], false), (true, true, false, Some(hero)));
        // The official full-field gutter is now usable by touch, rather
        // than only the inner text/icon lane.
        assert!(!frame(&full, Some(source), panel, false, tap(true), false).0);
        assert!(frame(&full, Some(source), panel, false, tap(false), false).0);
        assert!(!frame(&full, Some(source), panel, false, tap(true), false).0);
        assert!(!frame(&full, Some(next_source), panel, false, tap(false), false).0,
            "release from a retired snapshot must not open");
        assert!(!frame(&full, Some(next_source), panel, false, tap(true), false).0);
        assert!(frame(&full, Some(next_source), panel, false, tap(false), false).0,
            "a new same-snapshot contact remains available");

        // Do not promote 100% while charging, real low/faulted status or
        // an unowned full-looking value to a clickable information button.
        for (battery, owner) in [(&charging, Some(next_source)), (&fault, Some(next_source)),
            (&low, Some(next_source)), (&full, None)] {
            let previous = frame(&full, Some(next_source), panel, false, vec![], true);
            assert!(!previous.0);
            let passive = frame(battery, owner, panel, true, vec![], false);
            assert!(!passive.0 && !passive.1 && !passive.2 && passive.3 == Some(hud),
                "passive row neither steals focus nor transfers an old confirmation");
        }

        let cut = Rect::from_min_max(pos2(panel.left(), full_field.center().y), panel.right_bottom());
        assert!(!frame(&full, Some(next_source), cut, true, vec![], true).0,
            "partially clipped logical focus cannot open details");
    }
}

#[cfg(test)]
#[test]
fn qam_full_battery_child_retires_on_pack_identity_change() {
    use crate::bigpicture::focus::Focus;
    let at=Instant::now();
    let a=FullBatterySource::NativeSystem(at,3);
    let b=FullBatterySource::NativeSystem(at+Duration::from_millis(100),3);
    let wake=FullBatterySource::NativeSystem(at,4);
    check_full_battery_hero(a,b); // Actual hero, gamepad A, held replacement, fresh same-ticket tap.
    let full=BatteryTelemetry{state:ChargeState::Full,percent:Some(100),..Default::default()};
    assert!(exact_full_sample(a,Some((a,full.clone()))).is_some());
    assert!(exact_full_sample(a,Some((b,full.clone()))).is_none());
    assert!(exact_full_sample(b,Some((a,full.clone()))).is_none()); // a late older ticket
    assert!(exact_full_sample(a,Some((wake,full.clone()))).is_none());
    assert!(exact_full_sample(a,None).is_none()); // expired/missing cache is never renewed
    for (size, label) in [(vec2(560.,340.), "Batterie complètement chargée"),
        (vec2(1000.,600.), "Аккумулятор полностью заряжен")] {
        let ctx=egui::Context::default(); ui::install_fonts(&ctx);
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=egui::Rect::from_min_size(pos2(0.,0.),size);
        let mut focus=Focus::default();
        for i in 0..3 {
            let mut outcome=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(1.+i as f64/60.),
                ..Default::default()},|ui| {
                outcome=super::super::steam_ui::qam::performance::draw_full_battery_details(
                    ui,&mut focus,screen,1.5,label,i==2);
            });
            textures.finish(&mut out);
            assert_eq!(outcome, Some(i==2), "current Full detail, fresh confirmation exits");
        }
    }
}

#[cfg(test)]
#[test]
fn w52_full_battery_proof_rejects_a_and_touch_from_old_readouts() {
    let now = Instant::now();
    let first = FullBatterySource::Snapshot(now);
    let mut panel = Panel::default();
    panel.last_updated = Some(now);
    panel.snapshot = Some(TelemetrySnapshot {
        battery: BatteryTelemetry { percent: Some(100), state: ChargeState::Full, ..Default::default() },
        ..Default::default()
    });
    assert!(panel.full_battery_details(first, now).unwrap().contains("100%"));
    assert!(panel.full_battery_details(first, now + STATUS_MAX_AGE).is_none());
    panel.snapshot.as_mut().unwrap().battery.state = ChargeState::Charging;
    assert!(panel.full_battery_details(first, now).is_none(), "100% alone is not Full");
    panel.snapshot.as_mut().unwrap().battery.state = ChargeState::Full;
    panel.snapshot.as_mut().unwrap().battery.fault = true;
    assert!(panel.full_battery_details(first, now).is_none());
    panel = Panel::default();
    assert!(panel.full_battery_details(first, now).is_none());

    let key = FullBatteryHitKey { source: first, viewport: egui::ViewportId::ROOT,
        rect: egui::Rect::from_min_size(pos2(120.0, 10.0), vec2(270.0, 66.0)) };
    let next = FullBatteryHitKey { source: FullBatterySource::Snapshot(now + Duration::from_millis(10)), ..key };
    let mut hit = FullBatteryHit::default();
    assert!(!hit.admit(Some(key), 1, false, false, false, true));
    assert!(hit.admit(Some(key), 2, false, false, false, true), "fresh A uses presented hero");
    assert!(!hit.admit(Some(key), 3, true, true, false, false));
    assert!(!hit.admit(Some(next), 4, false, false, true, true), "release from previous sample");
    assert!(!hit.admit(Some(next), 5, false, false, true, true), "old release remains retired");
    assert!(!hit.admit(Some(next), 6, true, true, false, false));
    assert!(hit.admit(Some(next), 7, false, false, true, true), "new same-host touch");
    assert!(!hit.admit(None, 8, false, false, false, true));
    assert!(!hit.admit(Some(next), 9, false, false, true, true), "old gesture after cover");
}

fn render_thermals(rows: &mut DrawerRows<'_>, thermals: &ThermalTelemetry) {
    let thermal_status = format_thermals_summary(thermals);
    if super::is_steam_skin(rows.ui.ctx()) {
        // Keep the legacy focus identity and scrolling contract; a status row
        // still never consumes activation to change telemetry or settings.
        let height = super::super::steam_ui::qam::performance::thermal_row_height(
            rows.ui.painter(), rows.span.span(), rows.s, &thermal_status,
        );
        let rect = rows.next_rect(height);
        let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, qa_id("perf-thermals"), rect, clip, rows.place);
        if let Some(response) = hit.response {
            let _ = response.on_hover_text(&thermal_status);
        }
        super::super::steam_ui::qam::performance::draw(
            rows.ui,
            rect,
            rows.clip,
            rows.s,
            &super::super::steam_ui::qam::performance::PerformanceModel { thermal_status },
        );
    } else {
        status_row(rows, "perf-thermals", icons::FIRE, t!("Thermals"), &thermal_status, false);
    }
}


#[cfg(test)]
#[test]
fn m34j_thermal_readback_expires_real_ink_and_recovers_without_retargeting_focus() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect, Shape};

    fn painted(shape: &Shape, text: &str) -> bool {
        match shape {
            Shape::Text(glyphs) => !glyphs.galley.elided && glyphs.galley.job.text.contains(text),
            Shape::Vec(shapes) => shapes.iter().any(|s| painted(s, text)),
            _ => false,
        }
    }
    let now = Instant::now();
    let ttl = STATUS_MAX_AGE;
    let near = ttl - Duration::from_millis(1);
    let later = now + ttl + Duration::from_secs(1);
    let both = ThermalTelemetry { cpu_tenths_c: Some(483), gpu_tenths_c: Some(524) };
    let cpu = ThermalTelemetry { cpu_tenths_c: Some(491), gpu_tenths_c: None };
    let gpu = ThermalTelemetry { cpu_tenths_c: None, gpu_tenths_c: Some(531) };
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            for (width, scale) in [(252.0, 1.0), (480.0, 1.5)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 700.0));
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let id = qa_id("perf-thermals");
                focus.current = Some(id);
                let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
                let mut panel = Panel::default();
                panel.last_updated = Some(now);
                panel.snapshot = Some(TelemetrySnapshot {
                    thermals: both, thermal_observed_at: Some(now), ..Default::default()
                });
                let (tx, rx) = oneshot::channel();
                panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
                panel.lifecycle = Lifecycle::Refreshing;
                let mut frame = |panel: &Panel, at: Instant, active: bool, expected: ThermalTelemetry| {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin(ui, None, false);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus: &mut focus, clip: screen,
                            span: Rangef::new(350.0, 350.0 + width * scale),
                            y: 90.0, s: scale, active, place: Place::Page, open_style: true,
                        };
                        panel.render_thermal_readback(&mut rows, at);
                    });
                    textures.finish(&mut out);
                    if active {
                        assert_eq!(focus.current, Some(id), "same native read-only focus id");
                        assert!(ctx.read_response(id).is_some());
                    }
                    let has = |value: &str| out.shapes.iter().any(|s| painted(&s.shape, value));
                    for value in [483, 524, 491, 531] {
                        let wanted = expected.cpu_tenths_c == Some(value) || expected.gpu_tenths_c == Some(value);
                        assert_eq!(has(&format_temp_tenths(value)), wanted, "thermal ink: {lang:?}, {width}, {value}");
                    }
                    if expected == ThermalTelemetry::default() {
                        assert!(has(t!("Unavailable")), "localized unknown instead of stale temperature");
                    }
                };
                panel.poll_pending(now + near);
                frame(&panel, now + near, true, both);
                panel.poll_pending(now + ttl);
                assert!(panel.pending.is_some());
                frame(&panel, now + ttl, true, ThermalTelemetry::default());
                assert!(tx.send(TelemetrySnapshot { thermals: both, thermal_observed_at: Some(now),
                    ..Default::default() }).is_ok());
                panel.poll_pending(later);
                frame(&panel, later, true, ThermalTelemetry::default());
                for readings in [cpu, gpu, both] {
                    let (tx, rx) = oneshot::channel();
                    panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
                    assert!(tx.send(TelemetrySnapshot { thermals: readings, thermal_observed_at: Some(later),
                        ..Default::default() }).is_ok());
                    panel.poll_pending(later);
                    frame(&panel, later, true, readings);
                }
                panel.leave();
                frame(&panel, later, false, ThermalTelemetry::default());
                frame(&panel, later, true, ThermalTelemetry::default());
            }
        });
    }
}

#[cfg(test)]
#[test]
fn m4_performance_host_preserves_full_dual_thermal_values_and_focus() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect, Shape};

    fn painted(shape: &Shape, text: &str) -> bool {
        match shape {
            Shape::Text(glyphs) => !glyphs.galley.elided && glyphs.galley.job.text.contains(text),
            Shape::Vec(shapes) => shapes.iter().any(|s| painted(s, text)),
            _ => false,
        }
    }

    for active_skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), active_skin));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        let id = qa_id("perf-thermals");
        let status = ThermalTelemetry { cpu_tenths_c: Some(483), gpu_tenths_c: Some(524) };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(id);
            focus.begin(ui, None, true);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                // The Steam rail reserves space while AuroraDefault uses a
                // wider full drawer. Use their respective real row widths.
                span: if active_skin == ActiveSkin::SteamGameMode {
                    Rangef::new(390.0, 642.0)
                } else {
                    Rangef::new(130.0, 610.0)
                },
                y: 90.0, s: 1.0, active: true,
                place: Place::Page, open_style: true,
            };
            render_thermals(&mut rows, &status);
        });
        textures.finish(&mut out);
        assert!(ctx.read_response(id).is_some(), "read-only row remains navigable");
        for value in [format_temp_tenths(483), format_temp_tenths(524)] {
            assert!(
                out.shapes.iter().any(|s| painted(&s.shape, &value)),
                "thermal value must remain visible for {active_skin:?}: {value}"
            );
        }
    }
}


#[test]
fn m4_safe_console_status_host_keeps_read_only_focus_and_exact_values() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect, Shape, epaint::TextShape};

    fn painted_text<'a>(shape: &'a Shape, text: &str) -> Option<&'a TextShape> {
        match shape {
            Shape::Text(shape) if shape.galley.job.text == text => Some(shape),
            Shape::Vec(children) => children.iter().find_map(|child| painted_text(child, text)),
            _ => None,
        }
    }

    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
    let span = Rangef::new(390.0, 642.0);
    let top = 90.0;
    let multiline = "Virtual display\nNested Wayland output\nNo native output timing\nNo feedback";
    let cases = [
        ("perf-battery", icons::LIGHTNING, t!("Battery"), "12%", true),
        ("perf-battery", icons::LIGHTNING, t!("Battery"), "↑7.4\u{00a0}W · 32.1\u{00a0}°C", false),
        ("perf-framegen", icons::SPARKLE, framegen_request_row_label(), "2x", false),
        ("perf-fg-effective", icons::SPARKLE, framegen_row_label(), "Observed", false),
        ("perf-native-fps", icons::CHART_BAR, t!("Native FPS"), "41.3", false),
        ("perf-output-fps", icons::CHART_BAR, t!("Output FPS"), "81.7", false),
        ("perf-compositor", icons::STACK, t!("Compositor"), "Virtual display", false),
        ("perf-scanout", icons::EYE, t!("Direct scanout"), "No feedback", false),
        ("perf-compositor", icons::STACK, t!("Compositor"), multiline, false),
    ];

    for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
        for app_fonts in [false, true] {
            for (key, icon, label, value, alert) in cases {
                let case = format!("{skin:?}, app_fonts={app_fonts}, {key}, {value:?}");
                let id = qa_id(key);
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                if app_fonts {
                    ui::install_fonts(&ctx);
                }
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let mut next_y = 0.0;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        focus.current = Some(id);
                        focus.begin(ui, None, true);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus: &mut focus, clip: screen,
                            span, y: top, s: 1.0, active: true,
                            place: Place::Page, open_style: true,
                        };
                        status_row(&mut rows, key, icon, label, value, alert);
                        next_y = rows.y;
                    },
                );
                textures.finish(&mut out);

                let emitted = |text: &str| {
                    out.shapes
                        .iter()
                        .find_map(|s| painted_text(&s.shape, text).map(|shape| (shape, s.clip_rect)))
                        .unwrap_or_else(|| panic!("{case}: missing exact painted text {text:?}"))
                };
                let (label_shape, label_clip) = emitted(label);
                let (value_shape, value_clip) = emitted(value);
                let label_height = label_shape.galley.size().y;
                let value_height = value_shape.galley.size().y;
                // Use the actual painted font metrics, not a second call to the
                // host height helper or a fixed height for text that may wrap.
                let min_height = 66.0_f32;
                let expected_height = if skin == ActiveSkin::SteamGameMode && key != "perf-framegen" {
                    if label_shape.pos.x == value_shape.pos.x {
                        let value_top = 28.0_f32.max(7.0 + label_height + 4.0);
                        assert_eq!(value_shape.pos.y, top + value_top, "{case}: stacked value top");
                        min_height.max((value_top + value_height + 8.0).ceil())
                    } else {
                        min_height
                    }
                } else if label_shape.galley.rows.len() > 1 || value_shape.galley.rows.len() > 1 {
                    min_height.max(label_height + value_height + 26.0)
                } else {
                    min_height
                };
                if value == multiline {
                    assert!(value_shape.galley.rows.len() >= 4, "{case}: missing wrapped lines");
                    assert!(expected_height > min_height, "{case}: multiline row must expand");
                }

                let rect = Rect::from_min_size(pos2(span.min, top), vec2(span.span(), expected_height));
                assert_eq!(next_y, rect.bottom() + 10.0, "{case}: next row and exact gap");
                assert_eq!(focus.current, Some(id), "{case}: stable focus ID");
                assert_eq!(focus.focused(), Some((rect, Place::Page)), "{case}: scroll focus rect");
                let response = ctx.read_response(id).unwrap_or_else(|| panic!("{case}: missing hit"));
                assert_eq!(response.rect, rect, "{case}: exact response rect");
                assert_eq!(response.interact_rect, rect, "{case}: visible hit rect");

                let bounds = |shape: &TextShape, clip: Rect| {
                    let bounds = shape.galley.rect.translate(shape.pos.to_vec2());
                    assert!(
                        !shape.galley.elided && bounds.is_positive() && rect.intersect(clip).contains_rect(bounds),
                        "{case}: clipped or elided text {:?} at {bounds:?}",
                        shape.galley.job.text,
                    );
                    bounds
                };
                let label_bounds = bounds(label_shape, label_clip);
                let value_bounds = bounds(value_shape, value_clip);
                assert!(
                    label_bounds.right() <= value_bounds.left() || label_bounds.bottom() <= value_bounds.top(),
                    "{case}: label overlaps exact value",
                );
            }
        }
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn m34u_native_filter_diagnostics_requires_a_sampled_commit_in_this_visit() {
    use crate::odin_sway::game_scaling::{Failure, FailureKind, FilterReceipt, Mode, Receipt, Rect, Scope, Status, Ticket};
    use client::perf_profile::NativeTextureFilter as F;

    let key = QamFrameGenKey { owner: 17, login_epoch: 21, launch: (31, 43),
        viewport: egui::ViewportId::ROOT, configure: 53, page: 59 };
    let owner = Some((key.owner, key.login_epoch));
    let scope = Scope::new(key.owner, key.login_epoch, key.launch.0, key.launch.1).unwrap();
    let ticket = Ticket { connection_generation: 67, output_generation: 71, resource_generation: 73, seq: 79 };
    let geometry = Rect { x: 0, y: 0, width: 120, height: 80 };
    let mut receipt = Receipt { ticket, mode: Mode::Fit, filter: None, source: geometry,
        destination: Rect { width: 240, height: 160, ..geometry }, commit: 83 };
    let project = |status| native_diagnostic_sample(Some(key), owner, Some((scope, status)));

    assert_eq!(project(Status::Applied(receipt)), None); // geometry-only v1/v2
    for filter in [F::Linear, F::Nearest] {
        receipt.filter = Some(FilterReceipt { requested: filter, configured: Some(filter), sampled: Some(filter) });
        assert_eq!(project(Status::Applied(receipt)), Some(filter));
        for bad in [
            FilterReceipt { requested: filter, configured: Some(filter), sampled: None },
            FilterReceipt { requested: filter, configured: None, sampled: Some(filter) },
            FilterReceipt { requested: F::Native, configured: Some(filter), sampled: Some(filter) },
            FilterReceipt { requested: F::Linear, configured: Some(F::Nearest), sampled: Some(F::Nearest) },
            FilterReceipt { requested: F::Linear, configured: Some(F::Linear), sampled: Some(F::Nearest) },
        ] {
            assert_eq!(project(Status::Applied(Receipt { filter: Some(bad), ..receipt })), None);
        }
    }
    for wrong in [
        Ticket { connection_generation: 0, ..ticket }, Ticket { output_generation: 0, ..ticket },
        Ticket { resource_generation: 0, ..ticket }, Ticket { seq: 0, ..ticket },
    ] {
        assert_eq!(project(Status::Applied(Receipt { ticket: wrong, ..receipt })), None);
    }
    assert_eq!(project(Status::Applied(Receipt { commit: 0, ..receipt })), None);
    for status in [Status::Pending { ticket, mode: Mode::Fit }, Status::ResolutionPending, Status::Checking,
        Status::Ready(ticket), Status::NoManagedForeground, Status::ProviderUnavailable,
        Status::Failed { failure: Failure { ticket, mode: Mode::Fit, kind: FailureKind::Rejected },
            retry_ready: Some(ticket) }] {
        assert_eq!(project(status), None); // nothing persists from the accepted sample
    }
    let read = Some((scope, Status::Applied(receipt)));
    for next in [None, Some(QamFrameGenKey { owner: 18, ..key }),
        Some(QamFrameGenKey { login_epoch: 22, ..key }), Some(QamFrameGenKey { launch: (32, 43), ..key }),
        Some(QamFrameGenKey { launch: (31, 44), ..key })] {
        assert_eq!(native_diagnostic_sample(next, next.map(|k| (k.owner, k.login_epoch)), read), None);
    }
    assert_eq!(native_diagnostic_sample(Some(key), None, read), None);
    assert_eq!(native_diagnostic_sample(Some(key), Some((99, 21)), read), None);
    assert_eq!(native_diagnostic_sample(Some(key), owner, None), None);
}

#[test]
fn m34u_native_filter_diagnostics_wraps_reveals_and_keeps_stock_back() {
    use super::{Press, QuickAccess, Section, SectionState};
    use crate::bigpicture::{focus::{Dir, Place}, steam_skin_switch::ActiveSkin};
    use client::perf_profile::NativeTextureFilter as F;
    use egui::{Id, Rangef, Rect, Shape};

    fn shows(shape: &Shape, clip: Rect, text: &str) -> bool {
        match shape {
            Shape::Text(s) => s.galley.job.text == text && !s.galley.elided
                && clip.expand(0.1).contains_rect(s.galley.rect.translate(s.pos.to_vec2())),
            Shape::Vec(v) => v.iter().any(|s| shows(s, clip, text)),
            _ => false,
        }
    }
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(540.0, 232.0));
    let ids = [qa_id("perf-native-game-scaling"), qa_id("perf-native-game-scaling-filter")];
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let theme = ui::Theme::daylight();
            let mut section = SectionState::default();
            section.focus.current = Some(ids[0]);
            let mut time = 0.0;
            let mut paint = |section: &mut SectionState, dir, press, sample| {
                let mut height = 0.0;
                let mut filter_hit = None;
                time += 0.1;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), predicted_dt: 0.1, ..Default::default()
                }, |ui| {
                    section.scroll.step(ui);
                    section.focus.begin_drawer(ui, dir, press, |_| false, false);
                    let offset = section.scroll.pos;
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut section.focus, clip: screen,
                        span: Rangef::new(210.0, 408.0), y: 112.0-offset, s: scale, active: true,
                        place: Place::Page, open_style: true };
                    status_row(&mut rows, "perf-native-game-scaling", icons::MONITOR, "Sway", "Fit", false);
                    native_filter_status_row(&mut rows, sample, lang);
                    // A new sample can wrap onto a second line. Capture the hit
                    // rect after registration, before egui rotates the pass.
                    filter_hit = rows.ui.ctx().read_response(ids[1]).map(|r| r.rect);
                    height = rows.y + offset + super::STEAM_QAM_BOTTOM_SPACE * scale;
                    section.focus.end(&ids, ids[0]);
                });
                textures.finish(&mut out);
                (out, height, filter_hit)
            };
            let _ = paint(&mut section, None, false, None);
            let (_, height, _) = paint(&mut section, Some(Dir::Down), false, None);
            assert_eq!(section.focus.current, Some(ids[1]));
            section.reveal_steam_row(screen, height, scale, false, None);
            assert!(section.scroll.target > 0.0);
            for _ in 0..30 { let _ = paint(&mut section, None, false, None); }
            let label = format!("Sway · {}", i18n::tr_for_language(lang, "Scaling filter"));
            for (sample, key) in [(Some(F::Linear), "Linear"), (Some(F::Nearest), "Pixel"),
                (Some(F::Native), "Not measured"), (None, "Not measured")] {
                let (out, _, filter_hit) = paint(&mut section, None, true, sample);
                let rect = filter_hit.expect("filter registered in the painted pass");
                let (row, _) = section.focus.focused().expect("focused diagnostic row");
                assert_eq!(rect, row, "the complete current row must be interactive");
                let value = i18n::tr_for_language(lang, key);
                assert_eq!(section.focus.current, Some(ids[1]));
                assert!(screen.expand(0.1).contains_rect(rect), "{lang:?}, {scale}, {rect:?}");
                for text in [&*label, value] {
                    assert!(out.shapes.iter().any(|s| shows(&s.shape, s.clip_rect.intersect(rect), text)),
                        "{lang:?}, {scale}, {text}, row={rect:?}");
                }
            }
            let _ = paint(&mut section, Some(Dir::Up), false, None);
            assert_eq!(section.focus.current, Some(ids[0]));
            let _ = paint(&mut section, Some(Dir::Down), false, None);
            assert_eq!(section.focus.current, Some(ids[1]));
            let mut drawer = QuickAccess::new(1.0, Section::Performance);
            drawer.steam_mode = true;
            drawer.sections[Section::Performance.index()] = section;
            drawer.input(&[(Press::B, false)], 2.0);
            assert!(drawer.is_closing(), "read-only diagnostics do not intercept Back");
        }
    }
}

#[test]
fn w52_pipeline_saved_and_failure_status_rows_keep_full_text_at_scale() {
    use crate::bigpicture::{focus::{Focus,Place},steam_skin_switch::ActiveSkin};
    use egui::{Id,Rangef,Rect,Shape};
    fn complete(shape: &Shape, rect: Rect, text: &str) -> bool {
        match shape {
            Shape::Text(s) => s.galley.job.text == text && !s.galley.elided
                && rect.expand(0.1).contains_rect(s.galley.rect.translate(s.pos.to_vec2())),
            Shape::Vec(shapes) => shapes.iter().any(|s|complete(s,rect,text)),
            _ => false,
        }
    }
    let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(900.0,940.0));
    let title="Per-game pipeline request with current application scope";
    let value="LSFG-VK (LSFG 3x)\nSaved for the next launch\nThe pending runtime response has not been confirmed.";
    for scale in [1.0,1.25,1.42,1.5] {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_active_skin"),ActiveSkin::SteamGameMode));
        let theme=ui::Theme::daylight();
        let mut focus=Focus::default();
        let mut rect=Rect::NOTHING;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let id=qa_id("perf-game-pipeline");
            focus.current=Some(id);
            focus.begin(ui,None,true);
            let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:screen,
                span:Rangef::new(390.0,642.0),y:90.0,s:scale,active:true,place:Place::Page,open_style:true};
            status_row(&mut rows,"perf-game-pipeline",icons::SLIDERS,title,value,false);
            rect=Rect::from_min_max(pos2(390.0,90.0),pos2(642.0,rows.y-10.0*scale));
            assert!(rect.height()>66.0*scale);
        });
        textures.finish(&mut out);
        assert!(focus.exists(qa_id("perf-game-pipeline")));
        assert!(out.shapes.iter().any(|shape|complete(&shape.shape,rect,title)));
        assert!(out.shapes.iter().any(|shape|complete(&shape.shape,rect,value)));
    }
}

#[test]
fn w32_framegen_readout_never_aliases_output_in_a_short_steam_drawer() {
    use crate::bigpicture::focus::{Dir, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect, Shape};

    fn full_value(shape: &Shape, clip: Rect, text: &str) -> bool {
        match shape {
            Shape::Text(shape) => shape.galley.job.text == text && !shape.galley.elided
                && clip.expand(0.01).contains_rect(shape.galley.rect.translate(shape.pos.to_vec2())),
            Shape::Vec(children) => children.iter().any(|child| full_value(child, clip, text)),
            _ => false,
        }
    }

    // Active bypass can retain an independent output-rate measurement,
    // but an inactive producer cannot claim that measurement at all. Never
    // substitute the native or output rate for the localized FG status.
    let cases: [(&[u8], bool, &str, Option<&str>); 3] = [
        (br#"{"app_id":"42","launch_revision":5,"fg_active":true,"native_fps":41.3,"output_fps":81.7,"actual_gen_frames":2}"#, true, "41.3", Some("81.7")),
        (br#"{"app_id":"42","launch_revision":5,"fg_active":true,"passthrough_active":true,"native_fps":59.9,"output_fps":60.1,"actual_gen_frames":2}"#, false, "59.9", Some("60.1")),
        (br#"{"app_id":"42","launch_revision":5,"fg_active":false,"native_fps":59.9,"output_fps":60.1,"actual_gen_frames":2}"#, false, "59.9", None),
    ];
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 340.0));
    let same_rect = |a: Rect, b: Rect| {
        a.min.distance(b.min) < 0.01 && a.max.distance(b.max) < 0.01
    };
    for (raw, generated, expected_native, expected_output) in cases {
        let measured = super::framegen_status::parse_layer_report(raw, (42, 5));
        assert!(measured.is_some());
        assert_eq!(observed_framegen(measured), generated);
        let [native, output, count] = layer_readouts(measured);
        assert_eq!(native, expected_native);
        assert_eq!(output, expected_output.unwrap_or_else(|| t!("Not measured")));
        assert_eq!(count, if generated { "2" } else { t!("Not measured") });
        assert_ne!(native, output);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let full = effective_framegen_readout_for_lang(measured, DirectScanoutStatus::Unavailable, true, lang);
            let status_key = if generated { "Frame generation observed in this launch" } else { "Not confirmed" };
            assert_eq!(full, i18n::tr_for_language(lang, status_key));
            let values = [full.as_ref(), native.as_str(), output.as_str()];
            for s in [1.0, 1.25, 1.42, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                let theme = ui::Theme::daylight();
                let ids = [qa_id("perf-fg-effective"), qa_id("perf-native-fps"), qa_id("perf-output-fps")];
                let mut section = super::SectionState::default();
                let span = Rangef::new(390.0, 642.0);
                let mut time = 0.0;
                let mut paint = |section: &mut super::SectionState, dir: Option<Dir>| {
                    let mut allocated = [Rect::NOTHING; 3];
                    let mut viewport = Rect::NOTHING;
                    let mut content_height = 0.0;
                    let mut edge = dir;
                    // Deterministic synthetic frame intervals, not a sleep or
                    // forced scroll position; use the real Scroller::step.
                    time += 0.1;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), predicted_dt: 0.1,
                        ..Default::default()
                    }, |ui| {
                        viewport = screen.intersect(ui.clip_rect());
                        section.scroll.step(ui);
                        let offset = section.scroll.pos;
                        section.focus.begin_drawer(ui, edge.take(), false, |_| false, false);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus: &mut section.focus, clip: viewport,
                            span, y: viewport.top() + 44.0 - offset, s, active: true,
                            place: Place::Page, open_style: true,
                        };
                        // Exact production order (perf live readouts):
                        // measured status, native rate, output rate.
                        for (index, (key, icon, label, value)) in [
                            ("perf-fg-effective", icons::SPARKLE, framegen_row_label(), values[0]),
                            ("perf-native-fps", icons::CHART_BAR, t!("Native FPS"), values[1]),
                            ("perf-output-fps", icons::CHART_BAR, t!("Output FPS"), values[2]),
                        ].into_iter().enumerate() {
                            let top = rows.y;
                            status_row(&mut rows, key, icon, label, value, false);
                            allocated[index] = Rect::from_min_max(egui::pos2(span.min, top),
                                egui::pos2(span.max, rows.y - 10.0 * s));
                        }
                        content_height = rows.y + offset - viewport.top() + super::STEAM_QAM_BOTTOM_SPACE * s;
                        rows.focus.end(&ids, ids[2]);
                    });
                    textures.finish(&mut out);
                    assert!(viewport.is_positive());
                    assert!(ids.iter().all(|id| section.focus.exists(*id)));
                    assert!(allocated.windows(2).all(|pair|
                        pair[0].bottom() + 10.0 * s <= pair[1].top() + 0.01));
                    assert!(allocated.iter().all(|r| r.is_positive() && r.height() <= viewport.height()));
                    (out, allocated, content_height, viewport)
                };
                // W47's measured rows can scroll. Both directions must reveal
                // the selected whole row without confusing the three sources.
                for (dir, index) in [
                    (None, 0), (Some(Dir::Down), 1), (Some(Dir::Down), 2),
                    (Some(Dir::Up), 1), (Some(Dir::Up), 0),
                ] {
                    let selected = ids[index];
                    let (_, before, height, viewport) = paint(&mut section, dir);
                    assert_eq!(section.focus.current, Some(selected));
                    let unscrolled = before.map(|r| r.translate(vec2(0.0, section.scroll.pos)));
                    if unscrolled[2].bottom() + 10.0 * s < viewport.bottom() {
                        assert!(unscrolled.iter().all(|r| viewport.contains_rect(*r)));
                    }
                    let focused = section.focus.focused().expect("logical focused readout");
                    assert_eq!(focused.1, Place::Page);
                    assert!(same_rect(focused.0, before[index]));
                    section.reveal_steam_row(viewport, height, s, false, None);
                    assert!(section.scroll.target >= 0.0
                        && section.scroll.target <= (height - viewport.height()).max(0.0) + 0.01);

                    // Let the real animation reach its target on neutral
                    // registrations. A bounded synthetic time step makes
                    // this independent of wall-clock scheduling.
                    for _ in 0..24 {
                        let _ = paint(&mut section, None);
                        if (section.scroll.pos - section.scroll.target).abs() < 0.001 { break; }
                    }
                    assert!((section.scroll.pos - section.scroll.target).abs() < 0.001);
                    let (_, settled, _, settled_view) = paint(&mut section, None);
                    // Egui resolves pointer geometry from the last completed
                    // pass. Register identical settled geometry once more,
                    // instead of comparing a stale clipped response taken
                    // immediately after changing the scroll position.
                    let (out, after, _, actual_view) = paint(&mut section, None);
                    assert!(same_rect(actual_view, settled_view));
                    assert!(after.iter().zip(settled).all(|(now, old)| same_rect(*now, old)));
                    assert_eq!(section.focus.current, Some(selected));
                    assert!(same_rect(section.focus.focused().unwrap().0, after[index]));
                    assert!(actual_view.expand(0.01).contains_rect(after[index]),
                        "selected real row scrolls wholly into the short drawer (lang={lang:?}, scale={s})");
                    let actual = ctx.read_response(selected).expect("visible focused status response");
                    assert!(actual.enabled() && same_rect(actual.rect, after[index])
                        && same_rect(actual.interact_rect, after[index]),
                        "logical, actual registered and pointer geometry must agree: {actual:?} expected {:?}", after[index]);
                    assert!(out.shapes.iter().any(|sh| full_value(
                        &sh.shape, sh.clip_rect.intersect(actual_view).intersect(after[index]), values[index])),
                        "complete actual source value in its own row (lang={lang:?}, scale={s})");
                    for other in 0..3 {
                        if other == index { continue; }
                        assert!(!out.shapes.iter().any(|sh| full_value(
                            &sh.shape, sh.clip_rect.intersect(actual_view).intersect(after[index]), values[other])),
                            "frame-generation status, native and output FPS never alias");
                        // If another whole measured row is visible, retain
                        // the original whole-value-in-view assertion too.
                        if actual_view.expand(0.01).contains_rect(after[other]) {
                            assert!(out.shapes.iter().any(|sh| full_value(
                                &sh.shape, sh.clip_rect.intersect(actual_view).intersect(after[other]), values[other])));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn w47_performance_measured_rows_keep_full_values_and_drawer_order_at_100_125_150() {
    use crate::bigpicture::focus::{Dir, Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Id, Rangef, Rect, Shape};

    fn full_value(shape: &Shape, clip: Rect, expected: &str, exact: bool) -> bool {
        match shape {
            Shape::Text(text) => {
                let matches = if exact { text.galley.job.text == expected }
                    else { text.galley.job.text.contains(expected) };
                matches && !text.galley.elided
                    && clip.expand(0.01).contains_rect(Rect::from_min_size(text.pos, text.galley.size()))
            }
            Shape::Vec(children) => children.iter().any(|child| full_value(child, clip, expected, exact)),
            _ => false,
        }
    }

    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 720.0));
    let value = "Frame generation observed in this launch\nProvider readback for the active profile\nStatus is read-only until the next sample.";
    let samples = ThermalTelemetry { cpu_tenths_c: Some(483), gpu_tenths_c: Some(524) };
    let ids = [qa_id("perf-fg-effective"), qa_id("perf-thermals"), Id::new("w47-disabled-action-fixture")];
    for s in [1.0, 1.25, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        focus.current = Some(ids[0]);
        for (dir, expected) in [
            (None, ids[0]),
            (Some(Dir::Down), ids[1]),
            (Some(Dir::Down), ids[2]),
            (Some(Dir::Up), ids[1]),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, dir, false, |_| false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(418.0, 598.0), y: 38.0, s, active: true,
                    place: Place::Page, open_style: true,
                };
                status_row(&mut rows, "perf-fg-effective", icons::SPARKLE, framegen_row_label(), value, false);
                render_thermals(&mut rows, &samples);
                // Register the following logical control only. No handler, input
                // event, provider or command is needed to exercise drawer order.
                let tail = rows.next_rect(48.0);
                rows.focus.item(rows.ui, ids[2], tail, rows.clip, rows.place);
            });
            textures.finish(&mut out);
            assert_eq!(focus.current, Some(expected), "scale={s}");
            assert!(ids.iter().all(|id| focus.exists(*id)));
            let [status, thermals, tail] = ids.map(|id| ctx.read_response(id).unwrap().rect);
            assert!(status.height() > 66.0 * s, "scale={s}");
            assert!(status.bottom() <= thermals.top() && thermals.bottom() <= tail.top());
            assert!(screen.contains_rect(tail));
            assert!(out.shapes.iter().any(|entry| full_value(
                &entry.shape, entry.clip_rect.intersect(status), value, true,
            )));
            for measured in [format_temp_tenths(483), format_temp_tenths(524)] {
                assert!(out.shapes.iter().any(|entry| full_value(
                    &entry.shape, entry.clip_rect.intersect(thermals), &measured, false,
                )), "scale={s}: {measured}");
            }
        }
    }
}

/// Focusable read-only status row so D-pad Up/Down scrolls every metric cleanly
/// into view on the in-game layer with zero focus traps and zero write actions.
fn status_row(rows: &mut DrawerRows<'_>, key: &str, icon: &str, label: &str, value: &str, alert: bool) {
    let new_kind = match key {
        "perf-applied-source" => Some(super::ReadoutKind::AppliedProfile),
        "perf-system-draw" => Some(super::ReadoutKind::SystemDraw),
        "perf-battery" => Some(super::ReadoutKind::Battery),
        "perf-fg-effective" => Some(super::ReadoutKind::FrameGeneration),
        "perf-native-fps" => Some(super::ReadoutKind::NativeFps),
        "perf-output-fps" => Some(super::ReadoutKind::OutputFps),
        "perf-compositor" => Some(super::ReadoutKind::Compositor),
        "perf-scanout" => Some(super::ReadoutKind::DirectScanout),
        _ => None,
    };
    if super::is_steam_skin(rows.ui.ctx()) && let Some(kind) = new_kind {
        let height = super::super::steam_ui::qam::performance::readout_row_height(
            rows.ui.painter(), rows.span.span(), rows.s, kind, value,
        );
        super::draw_steam_performance_readout(rows, key, height, kind, value, alert);
        return;
    }
    let s = rows.s;
    let lane = (rows.span.span()-70.0*s).max(1.0);
    // On a narrow diagnostic card the sampler value has its own line.
    // Keep the icon with the title instead of reserving its column below it.
    let compact_filter = key == "perf-native-game-scaling-filter" && lane < 100.0*s;
    let value_inset = if compact_filter { 16.0 } else { 54.0 };
    let value_lane = if compact_filter { (rows.span.span()-32.0*s).max(1.0) } else { lane };
    let layout = |text: &str, size: f32, width: f32| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(),w::font_semibold(size*s),
            egui::Color32::PLACEHOLDER,width);
        job.wrap.break_anywhere = true;
        rows.ui.painter().layout_job(job)
    };
    let label_g = layout(label,15.5,lane);
    let value_g = layout(value,18.5,value_lane);
    let height = if label_g.rows.len() <= 1 && value_g.rows.len() <= 1 { 66.0 }
        else { (label_g.size().y + value_g.size().y + 26.0*s).max(66.0*s)/s };
    let rect = rows.next_rect(height);
    let (hit, steam_skin) = qa_tile(rows, qa_id(key), rect);
    if !rect.intersects(rows.clip) {
        return;
    }
    if key == "perf-framegen" && let Some(response) = hit.response.clone() {
        let _ = response.on_hover_text(value);
    }
    let p = &rows.ui.painter().with_clip_rect(rect.intersect(rows.clip));
    let palette = SteamSkinPalette::steam_deck_dark();
    let icon_color = if steam_skin && hit.focused {
        palette.focus_text
    } else if alert {
        rows.theme.danger
    } else {
        rows.theme.accent
    };
    let label_color = if steam_skin && hit.focused {
        palette.focus_subtext
    } else {
        rows.theme.text_dim
    };
    let value_color = if steam_skin && hit.focused {
        palette.focus_text
    } else if alert {
        rows.theme.danger
    } else {
        rows.theme.text
    };
    p.text(
        pos2(rect.left()+26.0*s, if compact_filter { rect.top()+22.0*s } else { rect.center().y }),
        Align2::CENTER_CENTER,
        icon,
        w::font(22.0 * s),
        icon_color,
    );
    let x = rect.left() + 54.0*s;
    let label_at = pos2(x,rect.top()+11.0*s);
    let value_at = pos2(rect.left()+value_inset*s,rect.bottom()-11.0*s-value_g.size().y);
    p.galley(label_at,label_g,label_color);
    p.galley(value_at,value_g,value_color);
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
        assert!(text.contains("8.4\u{00a0}W"), "{text}");
        assert!(text.contains("2h"), "{text}");
    }

    #[test]
    fn qam_full_pack_uses_online_input_only_when_terminal_power_is_negligible() {
        let pack = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=100\nPOWER_SUPPLY_STATUS=Full\nPOWER_SUPPLY_VOLTAGE_NOW=4300000\nPOWER_SUPPLY_CURRENT_NOW=-3662\nPOWER_SUPPLY_TEMP=320";
        let usb = "POWER_SUPPLY_NAME=qcom-battmgr-usb\nPOWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=1\nPOWER_SUPPLY_CURRENT_NOW=559000\nPOWER_SUPPLY_VOLTAGE_NOW=8682000";
        for state in ["Full", "Not charging"] {
            let pack = pack.replace("Full", state);
            let battery = select_system_battery([pack.as_str(), usb]);
            assert_eq!(battery.ac_input_mw, Some(4853));
            assert_eq!(battery.power_mw, None);
            assert!(format_battery_summary(&battery).contains("4.9\u{00a0}W"));
            let real = select_system_battery([&pack.replace("-3662", "300000"), usb]);
            assert_eq!(real.pack_readout().system_power_watts, Some(4.853));
            assert!(format_battery_summary(&real).contains("1.3\u{00a0}W"));
        }
        let offline = usb.replace("ONLINE=1", "ONLINE=0");
        let telemetry = select_system_battery([pack, &offline]);
        assert_eq!(telemetry.ac_input_mw, None);
        assert!(!format_battery_summary(&telemetry).contains("4.9"));
        let charging = select_system_battery([&pack.replace("Full", "Charging"), usb]);
        assert_eq!(charging.pack_readout().system_power_watts, None);
    }

    #[test]
    fn qam_uses_instantaneous_measurements_not_average_or_charge_input() {
        let base = "POWER_SUPPLY_NAME=qcom-battmgr-bat\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_TEMP=321\n";
        for primary in ["POWER_SUPPLY_POWER_NOW=7400000", "POWER_SUPPLY_POWER_NOW=0", ""] {
            let row = format!("{base}{primary}\nPOWER_SUPPLY_POWER_AVG=19000000\nPOWER_SUPPLY_VOLTAGE_NOW=3700000\nPOWER_SUPPLY_CURRENT_NOW=-2000000");
            let b = select_system_battery([row.as_str()]);
            assert_eq!(b.pack_readout().system_power_watts, None);
            assert!(format_battery_summary(&b).contains("↑7.4\u{00a0}W · 32.1\u{00a0}°C"));
        }
        let row = format!("{base}POWER_SUPPLY_POWER_AVG=19000000");
        assert!(!format_battery_summary(&select_system_battery([row.as_str()])).contains("\u{00a0}W"));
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
        assert!(text.contains("18.2\u{00a0}W"), "{text}");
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
        assert_eq!(panel.next_repaint_delay(now, false, false, true, None), None);
        assert!(panel.should_start_refresh(now, false, false));
        // Demo and isolated modes never spawn background refreshes or repaint timers.
        assert!(!panel.should_start_refresh(now, true, false));
        assert!(!panel.should_start_refresh(now, false, true));

        // Transition to Ready with a completed snapshot.
        panel.snapshot = Some(TelemetrySnapshot::default());
        panel.last_updated = Some(now);
        panel.lifecycle = Lifecycle::Ready;
        assert!(!panel.should_start_refresh(now + Duration::from_secs(1), false, false));
        let delay = panel.next_repaint_delay(now + Duration::from_secs(1), false, false, true, None);
        assert!(delay.is_some_and(|d| d >= Duration::from_secs(1) && d <= REFRESH_INTERVAL));
        // Unfocused drawer does not schedule background repaints.
        assert_eq!(panel.next_repaint_delay(now + Duration::from_secs(1), false, false, false, None), None);
        // Once TTL elapses, next visible frame triggers a refresh.
        assert!(panel.should_start_refresh(now + REFRESH_INTERVAL, false, false));

        // Leaving the tab or closing QAM returns to Dormant with zero scheduled repaints.
        panel.leave();
        assert_eq!(panel.lifecycle(), Lifecycle::Dormant);
        assert_eq!(panel.next_repaint_delay(now + Duration::from_secs(1), false, false, true, None), None);
        assert!(panel.snapshot.is_none());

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
        assert_eq!(format_watts(50), "0.1\u{00a0}W");
        assert_eq!(format_watts(8385), "8.4\u{00a0}W");
        assert_eq!(format_watts(15000), "15.0\u{00a0}W");
        assert_eq!(format_refresh_hz(0), None);
        assert_eq!(format_refresh_hz(120_000).as_deref(), Some("120 Hz"));
        assert_eq!(format_refresh_hz(59_940).as_deref(), Some("59.94 Hz"));
    }

    #[test]
    fn uevent_field_rejects_conflicting_duplicates_and_trims_values() {
        let uevent = "\
POWER_SUPPLY_NAME=odin
POWER_SUPPLY_CAPACITY= 50 
POWER_SUPPLY_CAPACITY=50
POWER_SUPPLY_STATUS=Charging
POWER_SUPPLY_STATUS=Discharging
OTHER_FIELD=1";
        assert_eq!(uevent_field(uevent, "NAME"), Some("odin"));
        assert_eq!(uevent_field(uevent, "CAPACITY"), Some("50"));
        assert_eq!(uevent_field(uevent, "STATUS"), None);
        assert_eq!(uevent_field(uevent, "MISSING"), None);
    }

    #[test]
    fn battery_percent_falls_back_to_energy_or_charge_and_survives_corrupt_values() {
        let invalid_capacity = "\
POWER_SUPPLY_CAPACITY=101
POWER_SUPPLY_ENERGY_EMPTY=0
POWER_SUPPLY_ENERGY_NOW=1500
POWER_SUPPLY_ENERGY_FULL=2000";
        assert_eq!(parse_battery_percent(invalid_capacity), Some(75));

        let charge_fallback = "\
POWER_SUPPLY_CAPACITY=not-a-number
POWER_SUPPLY_CHARGE_EMPTY=100
POWER_SUPPLY_CHARGE_NOW=1100
POWER_SUPPLY_CHARGE_FULL=2100";
        assert_eq!(parse_battery_percent(charge_fallback), Some(50));

        let conflicting_capacity = "\
POWER_SUPPLY_CAPACITY=50
POWER_SUPPLY_CAPACITY=60
POWER_SUPPLY_ENERGY_EMPTY=0
POWER_SUPPLY_ENERGY_NOW=100
POWER_SUPPLY_ENERGY_FULL=200";
        assert_eq!(parse_battery_percent(conflicting_capacity), Some(50));

        let zero_span = "\
POWER_SUPPLY_CAPACITY=200
POWER_SUPPLY_ENERGY_EMPTY=500
POWER_SUPPLY_ENERGY_NOW=500
POWER_SUPPLY_ENERGY_FULL=500";
        assert_eq!(parse_battery_percent(zero_span), None);
        assert_eq!(parse_battery_percent("POWER_SUPPLY_ENERGY_NOW=1\nPOWER_SUPPLY_ENERGY_FULL=0"), None);
        assert_eq!(parse_battery_percent("POWER_SUPPLY_CAPACITY=-5"), None);
        assert_eq!(parse_battery_percent("garbage"), None);

        let huge = format!(
            "POWER_SUPPLY_ENERGY_EMPTY=0\nPOWER_SUPPLY_ENERGY_NOW={}\nPOWER_SUPPLY_ENERGY_FULL={}",
            u64::MAX - 1,
            u64::MAX
        );
        assert_eq!(parse_battery_percent(&huge), Some(100));
    }

    #[test]
    fn power_parser_handles_zero_negative_huge_and_fallback_keys() {
        assert_eq!(parse_power_mw("POWER_SUPPLY_POWER_NOW=0\nPOWER_SUPPLY_POWER_AVG=5000000"), Some(5000));
        assert_eq!(parse_power_mw("POWER_SUPPLY_POWER_NOW=-8385000"), Some(8385));
        assert_eq!(parse_power_mw("POWER_SUPPLY_POWER_NOW=49999"), None);
        assert_eq!(parse_power_mw("POWER_SUPPLY_POWER_NOW=not-a-number"), None);
        assert_eq!(
            parse_power_mw(&format!("POWER_SUPPLY_POWER_NOW={}", i64::MIN)),
            None
        );
        assert_eq!(
            parse_power_mw(
                "POWER_SUPPLY_POWER_NOW=151000000\nPOWER_SUPPLY_POWER_AVG=25000000"
            ),
            Some(25000)
        );

        let current_fallback = "\
POWER_SUPPLY_VOLTAGE_NOW=3900000
POWER_SUPPLY_CURRENT_NOW=0
POWER_SUPPLY_CURRENT_AVG=-2000000";
        assert_eq!(parse_power_mw(current_fallback), Some(7800));

        let malformed_current = "\
POWER_SUPPLY_VOLTAGE_NOW=3900000
POWER_SUPPLY_CURRENT_NOW=oops
POWER_SUPPLY_CURRENT_AVG=2000000";
        assert_eq!(parse_power_mw(malformed_current), Some(7800));

        assert_eq!(
            parse_power_mw("POWER_SUPPLY_VOLTAGE_NOW=0\nPOWER_SUPPLY_CURRENT_NOW=2000000"),
            None
        );
        assert_eq!(
            parse_power_mw(
                "POWER_SUPPLY_VOLTAGE_NOW=9223372036854775807\nPOWER_SUPPLY_CURRENT_NOW=9223372036854775807"
            ),
            None
        );
    }

    #[test]
    fn remaining_time_parser_honors_sentinels_power_gate_and_avg_fallbacks() {
        let sentinel = "\
POWER_SUPPLY_TIME_TO_EMPTY_AVG=65535
POWER_SUPPLY_TIME_TO_EMPTY_NOW=3600";
        assert_eq!(parse_remaining_secs(sentinel, ChargeState::Discharging, None), Some(3600));
        assert_eq!(
            parse_remaining_secs(
                "POWER_SUPPLY_TIME_TO_EMPTY_AVG=0\nPOWER_SUPPLY_TIME_TO_EMPTY_NOW=700000",
                ChargeState::Discharging,
                None
            ),
            None
        );
        assert_eq!(parse_remaining_secs(sentinel, ChargeState::Unknown, None), None);

        let power_fallback = "\
POWER_SUPPLY_POWER_NOW=0
POWER_SUPPLY_POWER_AVG=-10000000
POWER_SUPPLY_ENERGY_NOW=20000000
POWER_SUPPLY_ENERGY_FULL=60000000";
        assert_eq!(
            parse_remaining_secs(power_fallback, ChargeState::Discharging, Some(10_000)),
            Some(7200)
        );
        assert_eq!(
            parse_remaining_secs(power_fallback, ChargeState::Discharging, Some(80)),
            None
        );

        let charging = "\
POWER_SUPPLY_POWER_NOW=10000000
POWER_SUPPLY_ENERGY_NOW=10000000
POWER_SUPPLY_ENERGY_FULL=30000000";
        assert_eq!(
            parse_remaining_secs(charging, ChargeState::Charging, Some(10_000)),
            Some(7200)
        );

        let current_fallback = "\
POWER_SUPPLY_CURRENT_NOW=0
POWER_SUPPLY_CURRENT_AVG=-2000000
POWER_SUPPLY_CHARGE_NOW=4000000
POWER_SUPPLY_CHARGE_FULL=8000000";
        assert_eq!(
            parse_remaining_secs(current_fallback, ChargeState::Discharging, None),
            Some(7200)
        );
        assert_eq!(
            parse_remaining_secs(current_fallback, ChargeState::Charging, None),
            Some(7200)
        );

        let too_long = "\
POWER_SUPPLY_POWER_NOW=1000000
POWER_SUPPLY_ENERGY_NOW=1000000000000";
        assert_eq!(
            parse_remaining_secs(too_long, ChargeState::Discharging, None),
            None
        );
    }

    #[test]
    fn battery_candidate_validation_scope_fault_and_temperature_filtering() {
        assert!(parse_system_battery_candidate("").is_none());
        assert!(
            parse_system_battery_candidate(
                "POWER_SUPPLY_TYPE=UPS\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_CAPACITY=50"
            )
            .is_none()
        );
        assert!(
            parse_system_battery_candidate(
                "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=Device\nPOWER_SUPPLY_CAPACITY=50"
            )
            .is_none()
        );
        assert!(
            parse_system_battery_candidate(
                "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=0\nPOWER_SUPPLY_CAPACITY=50"
            )
            .is_none()
        );
        assert!(
            parse_system_battery_candidate(
                "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=garbage\nPOWER_SUPPLY_CAPACITY=50"
            )
            .is_none()
        );
        assert!(
            parse_system_battery_candidate(
                "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=weird\nPOWER_SUPPLY_CAPACITY=50"
            )
            .is_none()
        );

        let unknown_scope_bat1 = "\
POWER_SUPPLY_NAME=bat1
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=Unknown
POWER_SUPPLY_CAPACITY=44";
        assert_eq!(select_system_battery([unknown_scope_bat1]).percent, Some(44));

        let unknown_scope_external = "\
POWER_SUPPLY_NAME=external-pack
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=Unknown
POWER_SUPPLY_CAPACITY=44";
        assert!(parse_system_battery_candidate(unknown_scope_external).is_none());

        let hot = "\
POWER_SUPPLY_NAME=battery
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=System
POWER_SUPPLY_PRESENT=1
POWER_SUPPLY_CAPACITY=55
POWER_SUPPLY_STATUS=Charging
POWER_SUPPLY_TIME_TO_FULL_AVG=1800
POWER_SUPPLY_TEMP=1600
POWER_SUPPLY_HEALTH=Hot";
        let telemetry = select_system_battery([hot]);
        assert!(telemetry.fault);
        assert_eq!(telemetry.percent, Some(55));
        assert_eq!(telemetry.state, ChargeState::Charging);
        assert_eq!(telemetry.remaining_secs, None);
        assert_eq!(telemetry.temp_tenths_c, None);

        let cold = "\
POWER_SUPPLY_NAME=battery
POWER_SUPPLY_TYPE=Battery
POWER_SUPPLY_SCOPE=System
POWER_SUPPLY_CAPACITY=20
POWER_SUPPLY_TEMP=-50
POWER_SUPPLY_HEALTH=Good";
        let telemetry = select_system_battery([cold]);
        assert!(!telemetry.fault);
        assert_eq!(telemetry.temp_tenths_c, Some(-50));
    }

    #[test]
    fn thermal_parsers_filter_sentinels_and_classify_domains() {
        assert_eq!(parse_thermal_millic("999"), None);
        assert_eq!(parse_thermal_millic("1000"), Some(10));
        assert_eq!(parse_thermal_millic("  42050\n"), Some(421));
        assert_eq!(parse_thermal_millic("150000"), Some(1500));
        assert_eq!(parse_thermal_millic("150001"), None);
        assert_eq!(parse_thermal_millic("-40000"), None);
        assert_eq!(parse_thermal_millic("-273000"), None);
        assert_eq!(parse_thermal_millic("not-a-number"), None);

        assert_eq!(classify_thermal_zone("cpuss-0"), Some(ThermalDomain::Cpu));
        assert_eq!(classify_thermal_zone("  CPU-THERMAL "), Some(ThermalDomain::Cpu));
        assert_eq!(classify_thermal_zone("x86_pkg_temp"), Some(ThermalDomain::Cpu));
        assert_eq!(classify_thermal_zone("gpuss-1"), Some(ThermalDomain::Gpu));
        assert_eq!(classify_thermal_zone("adreno-thermal"), Some(ThermalDomain::Gpu));
        assert_eq!(classify_thermal_zone("battery"), None);
        assert_eq!(classify_thermal_zone("nsp-0"), None);
        assert_eq!(classify_thermal_zone("display-thermal"), None);
        assert_eq!(classify_thermal_zone(""), None);
        assert_eq!(classify_thermal_zone("mystery-zone"), None);

        let readings = [
            ("cpuss-0", "bad"),
            ("cpuss-1", "44000"),
            ("gpuss-0", "55000"),
        ];
        let thermals = parse_thermal_readings(readings);
        assert_eq!(thermals.cpu_tenths_c, Some(440));
        assert_eq!(thermals.gpu_tenths_c, Some(550));
        assert_eq!(parse_thermal_readings([("cpu-thermal", "bad")]), ThermalTelemetry::default());
    }

    #[test]
    fn drm_connector_validation_sorting_and_merge_ordering() {
        assert_eq!(short_drm_connector_name("card1-DP-1").as_deref(), Some("DP-1"));
        assert_eq!(short_drm_connector_name("card1-"), None);
        assert_eq!(short_drm_connector_name("card1-DP-1/../../etc"), None);
        assert_eq!(
            short_drm_connector_name("card1-DP-123456789012345678901234567890123"),
            None
        );

        let dual = classify_drm_connectors([
            DrmConnector { name: "card1-eDP-1", connected: true, enabled: Some(true) },
            DrmConnector { name: "card1-DP-1", connected: true, enabled: Some(true) },
        ]);
        assert_eq!(dual, DisplayTopology::Dual { refresh_mhz: None });

        let disabled_but_connected = classify_drm_connectors([
            DrmConnector { name: "card1-DSI-1", connected: true, enabled: Some(false) },
            DrmConnector { name: "card1-DP-1", connected: true, enabled: Some(false) },
        ]);
        assert_eq!(disabled_but_connected, DisplayTopology::Dual { refresh_mhz: None });

        let unknown = classify_drm_connectors([
            DrmConnector { name: "card1-DP-1", connected: false, enabled: Some(true) },
            DrmConnector { name: "card1-Writeback-1", connected: true, enabled: Some(true) },
        ]);
        assert_eq!(unknown, DisplayTopology::Unknown);

        let multi_external = classify_drm_connectors([
            DrmConnector { name: "card1-HDMI-A-1", connected: true, enabled: Some(true) },
            DrmConnector { name: "card1-DP-1", connected: true, enabled: Some(true) },
        ]);
        assert_eq!(
            multi_external,
            DisplayTopology::DockedExternal {
                connector: Some("DP-1".into()),
                refresh_mhz: None,
            }
        );

        let bad_label = classify_drm_connectors([DrmConnector {
            name: "card1-DP-123456789012345678901234567890123",
            connected: true,
            enabled: Some(true),
        }]);
        assert_eq!(
            bad_label,
            DisplayTopology::DockedExternal {
                connector: None,
                refresh_mhz: None,
            }
        );

        let virtual_only = merge_sway_display(
            DisplayTelemetry::default(),
            false,
            false,
            true,
            None,
            Some(60_000),
            Some(false),
        );
        assert_eq!(virtual_only.topology, DisplayTopology::Virtual);
        assert_eq!(virtual_only.hdr, HdrStatus::Off);
        let text = format_display_summary(&virtual_only);
        assert!(text.contains(t!("Virtual display")), "{text}");
        assert!(text.contains(t!("SDR")), "{text}");

        let dual_sway = merge_sway_display(
            DisplayTelemetry::default(),
            true,
            true,
            false,
            Some("DP-1"),
            Some(165_000),
            None,
        );
        let text = format_display_summary(&dual_sway);
        assert!(text.contains(t!("Internal + External")), "{text}");
        assert!(text.contains("165 Hz"), "{text}");

        let sanitized = merge_sway_display(
            DisplayTelemetry::default(),
            false,
            true,
            false,
            Some("  DP 1\nhack "),
            None,
            None,
        );
        assert_eq!(
            sanitized.topology,
            DisplayTopology::DockedExternal {
                connector: None,
                refresh_mhz: None,
            }
        );
        let text = format_display_summary(&sanitized);
        assert!(text.contains(t!("Docked external")), "{text}");
        assert!(!text.contains("hack"), "{text}");

        let off = merge_hdr_capability(virtual_only, true);
        assert_eq!(off.hdr, HdrStatus::Off);
        assert_eq!(
            merge_hdr_capability(DisplayTelemetry::default(), true).hdr,
            HdrStatus::CapableUnknown
        );
        assert_eq!(
            merge_hdr_capability(DisplayTelemetry::default(), false).hdr,
            HdrStatus::NotDetected
        );
    }

    #[test]
    fn compositor_detection_precedence_and_fallback_markers() {
        let gamescope = detect_compositor(&CompositorEnv {
            xdg_current_desktop: Some("sway"),
            swaysock: Some("/run/user/1000/sway.sock"),
            gamescope_display: Some("gamescope-0"),
            ..Default::default()
        });
        assert_eq!(gamescope, CompositorKind::Gamescope);

        let sway_gles = detect_compositor(&CompositorEnv {
            swaysock: Some("/run/user/1000/sway.sock"),
            aurora_sway_renderer: Some(" VULKAN "),
            wlr_renderer: Some("gles2"),
            ..Default::default()
        });
        assert_eq!(sway_gles, CompositorKind::SwayVulkan);

        let sway_gles2 = detect_compositor(&CompositorEnv {
            swaysock: Some("sway.sock"),
            wlr_renderer: Some("gles2"),
            ..Default::default()
        });
        assert_eq!(sway_gles2, CompositorKind::SwayGles2);

        let sway_default = detect_compositor(&CompositorEnv {
            aurora_sway_pid: Some("1234"),
            ..Default::default()
        });
        assert_eq!(sway_default, CompositorKind::SwayWayland);

        let kwin = detect_compositor(&CompositorEnv {
            wayland_display: Some("wayland-0"),
            kde_full_session: Some("true"),
            ..Default::default()
        });
        assert_eq!(kwin, CompositorKind::KwinWayland);

        let hyprland = detect_compositor(&CompositorEnv {
            wayland_display: Some("wayland-1"),
            hyprland_sig: Some("abc"),
            ..Default::default()
        });
        assert_eq!(hyprland, CompositorKind::Hyprland);

        let wayland = detect_compositor(&CompositorEnv {
            wayland_display: Some("wayland-1"),
            xdg_current_desktop: Some("  "),
            ..Default::default()
        });
        assert_eq!(wayland, CompositorKind::Wayland);

        assert_eq!(
            detect_compositor(&CompositorEnv { x11_display: Some(":0"), ..Default::default() }),
            CompositorKind::X11
        );
        assert_eq!(
            detect_compositor(&CompositorEnv { is_windows: true, ..Default::default() }),
            CompositorKind::Windows
        );
        assert_eq!(
            detect_compositor(&CompositorEnv { is_macos: true, ..Default::default() }),
            CompositorKind::MacOs
        );
        assert_eq!(detect_compositor(&CompositorEnv::default()), CompositorKind::Unknown);
    }

    #[test]
    fn formatter_edge_cases_do_not_overflow_and_include_partial_telemetry() {
        assert_eq!(format_watts(0), "0.0\u{00a0}W");
        assert_eq!(format_watts(u32::MAX), "4294967.3\u{00a0}W");
        assert_eq!(format_duration_compact(0), t!("< 1m"));
        assert_eq!(format_duration_compact(u32::MAX), "1193046h 28m");
        assert_eq!(format_refresh_hz(1).as_deref(), Some("0.001 Hz"));
        assert_eq!(format_refresh_hz(60_050).as_deref(), Some("60.05 Hz"));
        assert_eq!(format_refresh_hz(60_500).as_deref(), Some("60.5 Hz"));
        assert_eq!(format_refresh_hz(u32::MAX).as_deref(), Some("4294967.295 Hz"));
        assert_eq!(format_temp_tenths(0), "0.0 °C");
        assert_eq!(format_temp_tenths(-55), "-5.5 °C");
        assert_eq!(format_temp_tenths(-1), "-0.1 °C");
        assert_eq!(format_temp_tenths(1500), "150.0 °C");

        let temp_only = BatteryTelemetry { temp_tenths_c: Some(342), ..Default::default() };
        let text = format_battery_summary(&temp_only);
        assert!(text.contains("34.2\u{00a0}°C"), "{text}");

        let eta_only = BatteryTelemetry { remaining_secs: Some(3600), ..Default::default() };
        assert_eq!(format_battery_summary(&eta_only), t!("Unavailable"));

        let power_and_temp = BatteryTelemetry {
            power_mw: Some(5000),
            temp_tenths_c: Some(342),
            ..Default::default()
        };
        let text = format_battery_summary(&power_and_temp);
        assert!(text.contains("5.0\u{00a0}W"), "{text}");
        assert!(text.contains("5.0\u{00a0}W · 34.2\u{00a0}°C"), "{text}");

        let faulted = BatteryTelemetry {
            fault: true,
            temp_tenths_c: Some(450),
            ..Default::default()
        };
        let text = format_battery_summary(&faulted);
        assert!(text.contains(t!("Battery fault")), "{text}");
        assert!(text.contains("45.0\u{00a0}°C"), "{text}");

        let empty_connector = DisplayTelemetry {
            topology: DisplayTopology::DockedExternal {
                connector: Some("   ".into()),
                refresh_mhz: Some(0),
            },
            hdr: HdrStatus::Unknown,
        };
        assert_eq!(format_display_summary(&empty_connector), t!("Docked external"));

        let hdr_off = DisplayTelemetry {
            topology: DisplayTopology::Unknown,
            hdr: HdrStatus::Off,
        };
        let text = format_display_summary(&hdr_off);
        assert!(text.contains(t!("Unknown")), "{text}");
        assert!(text.contains(t!("SDR")), "{text}");

        let partial = format_compositor_summary(
            CompositorKind::Hyprland,
            DirectScanoutStatus::Partial { confirmed: 30, frames: 60 },
        );
        assert!(partial.contains("Hyprland"), "{partial}");
        assert!(partial.contains("30/60"), "{partial}");
        assert_eq!(
            format_decky_summary(DeckyPluginsStatus::Unavailable),
            t!("Unavailable")
        );
        assert!(format_decky_summary(DeckyPluginsStatus::InstalledLocal { installed: 0 }).contains('0'));
    }

    #[test]
    fn scanout_counts_clamp_and_sys_battery_merge_preserves_live_values() {
        assert_eq!(
            scanout_from_counts(10, 20),
            DirectScanoutStatus::Active { confirmed: 10, frames: 10 }
        );
        assert_eq!(
            scanout_from_counts(10, 5),
            DirectScanoutStatus::Partial { confirmed: 5, frames: 10 }
        );
        assert_eq!(scanout_from_counts(0, 5), DirectScanoutStatus::NoRecentFrames);

        let merged = merge_sys_battery(BatteryTelemetry::default(), Some(55), true);
        assert_eq!(merged.percent, Some(55));
        assert_eq!(merged.state, ChargeState::Charging);
        let measured = BatteryTelemetry { power_mw: Some(7400), ..Default::default() };
        for ac_hint in [false, true] {
            assert_eq!(merge_sys_battery(measured, Some(55), ac_hint).pack_readout().charging, None);
        }

        let existing = BatteryTelemetry {
            percent: Some(70),
            state: ChargeState::Discharging,
            ..Default::default()
        };
        let merged = merge_sys_battery(existing, Some(55), true);
        assert_eq!(merged.percent, Some(70));
        assert_eq!(merged.state, ChargeState::Discharging);

        let no_fallback = merge_sys_battery(BatteryTelemetry::default(), None, true);
        assert_eq!(no_fallback.percent, None);
        assert_eq!(no_fallback.state, ChargeState::Unknown);

        let current = BatteryTelemetry {
            percent: Some(56), state: ChargeState::Charging, remaining_secs: None,
            ..Default::default()
        };
        assert_eq!(compatibility_qam_battery(Some(Some(current)), Some(70)), current);
        assert_eq!(compatibility_qam_battery(Some(None), Some(70)), BatteryTelemetry::default());
        let percent_only = compatibility_qam_battery(None, Some(70));
        assert_eq!((percent_only.percent, percent_only.state, percent_only.remaining_secs),
            (Some(70), ChargeState::Unknown, None));
    }

    #[test]
    fn panel_repaint_delay_clamps_to_minimum_before_and_after_ttl() {
        let now = Instant::now();
        let mut panel = Panel::default();
        panel.snapshot = Some(TelemetrySnapshot::default());
        panel.last_updated = Some(now);
        panel.lifecycle = Lifecycle::Ready;

        let just_before_ttl = now + REFRESH_INTERVAL - Duration::from_millis(10);
        assert_eq!(
            panel.next_repaint_delay(just_before_ttl, false, false, true, None),
            Some(MIN_REPAINT_DELAY)
        );
        let far_future = now + Duration::from_secs(1_000_000);
        assert_eq!(
            panel.next_repaint_delay(far_future, false, false, true, None),
            Some(MIN_REPAINT_DELAY)
        );
        assert!(panel.should_start_refresh(far_future, false, false));
        assert_eq!(
            panel.next_repaint_delay(now, true, false, true, None),
            None
        );
        assert_eq!(
            panel.next_repaint_delay(now, false, true, true, None),
            None
        );
    }

    #[test]
    fn drm_scanout_json_distinguishes_odin3_direct_scanout_and_gpu_composite() {
        // Real Odin 3 Sway Vulkan --lab-on direct scanout snapshot (rotation_mask 8 = 270°, 1920x1080 -> 1080x1920).
        let direct_ndjson = br#"{"t_ns":123456,"plane":42,"type":"primary","crtc":118,"fb":201,"stable":true,"rotation_mask":8,"source_xywh":[0.0,0.0,1920.0,1080.0],"destination":[1080,1920],"origin":[0,0],"panel_crtc":118,"zpos":0,"alpha":65535,"pixel_blend_mode":0,"buffer":[1920,1080],"fourcc":"XR24","modifier":"0x0","qcom_compressed":false}"#;
        let direct = classify_drm_scanout_probe(ScanoutProbeInput::Json(direct_ndjson));
        assert_eq!(
            direct,
            DirectScanoutStatus::HardwareDirect {
                rotation_mask: 8,
                buffer: [1920, 1080],
                destination: [1080, 1920],
            }
        );
        let formatted = format_scanout_summary(direct);
        assert!(formatted.contains(t!("Hardware direct scanout|DRM evidence")), "{formatted}");
        assert!(formatted.contains("1920×1080"), "{formatted}");
        assert!(formatted.contains("1080×1920"), "{formatted}");
        assert!(formatted.contains("270°"), "{formatted}");

        // --reverse panel orientation (rotation_mask 2 = 90°) also classifies as hardware direct scanout.
        let reverse_ndjson = br#"{"plane":42,"type":"primary","crtc":118,"fb":202,"stable":true,"rotation_mask":2,"destination":[1080,1920],"panel_crtc":118,"buffer":[1920,1080]}"#;
        let reverse = parse_drm_scanout_json(reverse_ndjson);
        assert_eq!(
            reverse,
            DirectScanoutStatus::HardwareDirect {
                rotation_mask: 2,
                buffer: [1920, 1080],
                destination: [1080, 1920],
            }
        );
        assert!(format_scanout_summary(reverse).contains("90°"));

        // GPU composition snapshot (rotation_mask 1 = 0°, portrait 1080x1920 compositor framebuffer).
        let composite_ndjson = br#"{"t_ns":123457,"plane":42,"type":"primary","crtc":118,"fb":205,"stable":true,"rotation_mask":1,"destination":[1080,1920],"panel_crtc":118,"buffer":[1080,1920],"fourcc":"XR24","qcom_compressed":true}"#;
        let composite = classify_drm_scanout_probe(ScanoutProbeInput::Json(composite_ndjson));
        assert_eq!(composite, DirectScanoutStatus::GpuComposite { buffer: [1080, 1920] });
        let formatted = format_scanout_summary(composite);
        assert!(formatted.contains(t!("GPU composite|DRM evidence")), "{formatted}");
        assert!(formatted.contains("1080×1920"), "{formatted}");

        // Active overlay plane on the same CRTC downgrades from single-plane direct scanout to GPU composite.
        let with_overlay = concat!(
            r#"{"plane":42,"type":"primary","crtc":118,"fb":201,"stable":true,"rotation_mask":8,"destination":[1080,1920],"panel_crtc":118,"buffer":[1920,1080]}"#,
            "\n",
            r#"{"plane":48,"type":"overlay","crtc":118,"fb":210,"stable":true,"rotation_mask":1,"destination":[360,1920],"panel_crtc":118,"buffer":[360,1920]}"#,
        );
        assert_eq!(
            parse_drm_scanout_json(with_overlay.as_bytes()),
            DirectScanoutStatus::GpuComposite { buffer: [1920, 1080] }
        );

        // Multi-CRTC dual display: panel_crtc filters out external CRTC planes cleanly.
        let dual_crtc = concat!(
            r#"{"plane":42,"type":"primary","crtc":118,"fb":201,"stable":true,"rotation_mask":8,"destination":[1080,1920],"panel_crtc":118,"buffer":[1920,1080]}"#,
            "\n",
            r#"{"plane":60,"type":"primary","crtc":122,"fb":300,"stable":true,"rotation_mask":1,"destination":[3840,2160],"panel_crtc":118,"buffer":[3840,2160]}"#,
        );
        assert_eq!(
            parse_drm_scanout_json(dual_crtc.as_bytes()),
            DirectScanoutStatus::HardwareDirect {
                rotation_mask: 8,
                buffer: [1920, 1080],
                destination: [1080, 1920],
            }
        );

        // JSON array format is also accepted.
        let json_array = br#"[{"plane":42,"type":"primary","crtc":118,"fb":201,"stable":true,"rotation_mask":1,"destination":[1080,1920],"panel_crtc":118,"buffer":[1080,1920]}]"#;
        assert_eq!(
            parse_drm_scanout_json(json_array),
            DirectScanoutStatus::GpuComposite { buffer: [1080, 1920] }
        );
    }

    #[test]
    fn drm_scanout_json_handles_unstable_virtual_malformed_oversized_and_timeouts() {
        // Unstable plane read or null buffer reports Unconfirmed, never direct scanout.
        let unstable = br#"{"plane":42,"type":"primary","crtc":118,"fb":201,"stable":false,"rotation_mask":8,"destination":[1080,1920],"panel_crtc":118,"buffer":null}"#;
        assert_eq!(parse_drm_scanout_json(unstable), DirectScanoutStatus::Unconfirmed);

        let null_buf = br#"{"plane":42,"type":"primary","crtc":118,"fb":201,"stable":true,"rotation_mask":8,"destination":[1080,1920],"panel_crtc":118,"buffer":null}"#;
        assert_eq!(parse_drm_scanout_json(null_buf), DirectScanoutStatus::Unconfirmed);

        // Virtual output, timeout, and unavailable probe outcomes stay distinct and fail safe.
        assert_eq!(
            classify_drm_scanout_probe(ScanoutProbeInput::VirtualOutput),
            DirectScanoutStatus::VirtualOutput
        );
        assert_eq!(format_scanout_summary(DirectScanoutStatus::VirtualOutput), t!("Virtual output|scanout evidence"));
        assert_eq!(
            classify_drm_scanout_probe(ScanoutProbeInput::TimedOut),
            DirectScanoutStatus::Unavailable
        );
        assert_eq!(
            classify_drm_scanout_probe(ScanoutProbeInput::Unavailable),
            DirectScanoutStatus::Unavailable
        );

        // Malformed, truncated, empty, non-UTF-8, conflicting panel_crtc, and oversized payloads fail closed.
        for bad in [
            b"".as_slice(),
            b"   \n\t ",
            b"{truncated",
            b"{\"plane\":42,\"type\":\"primary\"}",
            b"\xff\xfe\x00",
            b"{\"plane\":42,\"type\":\"primary\",\"crtc\":118,\"fb\":201,\"stable\":true,\"rotation_mask\":8,\"destination\":[1080,1920],\"panel_crtc\":118,\"buffer\":[1920,1080]}\n{\"plane\":43,\"type\":\"overlay\",\"crtc\":118,\"fb\":202,\"stable\":true,\"rotation_mask\":1,\"destination\":[1080,1920],\"panel_crtc\":119,\"buffer\":[1080,1920]}",
        ] {
            assert_eq!(parse_drm_scanout_json(bad), DirectScanoutStatus::Unavailable);
        }

        let oversized = vec![b' '; MAX_PLANES_JSON_BYTES + 1];
        assert_eq!(parse_drm_scanout_json(&oversized), DirectScanoutStatus::Unavailable);
    }

    #[test]
    fn merge_scanout_status_reconciles_drm_sway_and_virtual_outputs() {
        let hw = DirectScanoutStatus::HardwareDirect {
            rotation_mask: 8,
            buffer: [1920, 1080],
            destination: [1080, 1920],
        };
        let gpu = DirectScanoutStatus::GpuComposite { buffer: [1080, 1920] };
        let sway_active = DirectScanoutStatus::Active { confirmed: 60, frames: 60 };
        let internal = DisplayTopology::Internal { refresh_mhz: Some(120_000) };

        // Virtual topology never falsely reports hardware direct scanout.
        assert_eq!(
            merge_scanout_status(hw, None, &DisplayTopology::Virtual),
            DirectScanoutStatus::VirtualOutput
        );
        assert_eq!(
            merge_scanout_status(hw, Some(DirectScanoutStatus::Virtual(30)), &DisplayTopology::Virtual),
            DirectScanoutStatus::Virtual(30)
        );
        assert_eq!(
            merge_scanout_status(DirectScanoutStatus::VirtualOutput, None, &internal),
            DirectScanoutStatus::VirtualOutput
        );

        // Live hardware direct scanout takes priority on a physical panel.
        assert_eq!(merge_scanout_status(hw, Some(sway_active), &internal), hw);

        // Live GPU composite is shown when Sway has no active direct-scanout proof,
        // while preserving pre-menu Sway direct-scanout proof while QAM is open.
        assert_eq!(merge_scanout_status(gpu, None, &internal), gpu);
        assert_eq!(
            merge_scanout_status(gpu, Some(DirectScanoutStatus::NoRecentFrames), &internal),
            gpu
        );
        assert_eq!(merge_scanout_status(gpu, Some(sway_active), &internal), sway_active);

        // Unavailable DRM probe falls back cleanly to Sway feedback or Unavailable.
        assert_eq!(
            merge_scanout_status(DirectScanoutStatus::Unavailable, Some(sway_active), &internal),
            sway_active
        );
        assert_eq!(
            merge_scanout_status(DirectScanoutStatus::Unavailable, None, &internal),
            DirectScanoutStatus::Unavailable
        );
    }

    #[test]
    fn odin3_qcom_battmgr_full_battery_trickle_suppresses_bogus_wattage() {
        // Real Odin 3 qcom-battmgr Full-battery trickle fixture:
        // V*I = 4.376839 V * 0.000610 A ≈ 2.67 mW (< 50 mW idle threshold),
        // while POWER_NOW reports a bogus ~72.4 W.
        let minimal_trickle = "\
POWER_SUPPLY_STATUS=Full
POWER_SUPPLY_VOLTAGE_NOW=4376839
POWER_SUPPLY_CURRENT_NOW=-610
POWER_SUPPLY_POWER_NOW=72433729";
        assert_eq!(parse_power_mw(minimal_trickle), None);

        let full_uevent = format!(
            "POWER_SUPPLY_NAME=qcom-battmgr-bat\n\
POWER_SUPPLY_TYPE=Battery\n\
POWER_SUPPLY_SCOPE=System\n\
POWER_SUPPLY_PRESENT=1\n\
POWER_SUPPLY_CAPACITY=100\n\
POWER_SUPPLY_TEMP=300\n\
{minimal_trickle}"
        );
        let battery = select_system_battery([full_uevent.as_str()]);
        assert_eq!(battery.percent, Some(100));
        assert_eq!(battery.state, ChargeState::Full);
        assert_eq!(battery.power_mw, None);
        assert_eq!(battery.remaining_secs, None);
        assert!(!battery.fault);
        let summary = format_battery_summary(&battery);
        assert!(summary.contains("100%"), "{summary}");
        assert!(summary.contains(t!("Fully charged")), "{summary}");
        assert!(!summary.contains("72.4\u{00a0}W"), "{summary}");

        // Under light active load (~1.1 W) with the same bogus 72.4 W POWER_NOW,
        // parse_power_mw falls back to realistic V*I (~1094 mW) rather than 72.4 W.
        let light_load = "\
POWER_SUPPLY_STATUS=Discharging
POWER_SUPPLY_VOLTAGE_NOW=4376839
POWER_SUPPLY_CURRENT_NOW=-250000
POWER_SUPPLY_POWER_NOW=72433729";
        assert_eq!(parse_power_mw(light_load), Some(1094));
    }

    #[test]
    fn w21_04_qam_performance_shows_distinct_native_and_output_fps_with_scanout_truth() {
        use super::super::framegen_status::parse_layer_report;
        let key = (9, 12);
        let report = parse_layer_report(br#"{"app_id":"9","launch_revision":12,"fg_active":true,"native_fps":41.3,"output_fps":81.7,"actual_gen_frames":13}"#, key);
        assert_eq!(layer_readouts(report), ["41.3", "81.7", "13"]);
        assert!(observed_framegen(report));
        for (feedback, direct) in [
            (DirectScanoutStatus::HardwareDirect { rotation_mask: 8, buffer: [1920, 1080], destination: [1080, 1920] }, Some(true)),
            (scanout_from_counts(5, 5), Some(true)), (scanout_from_counts(5, 0), Some(false)),
            (scanout_from_counts(5, 2), None), (DirectScanoutStatus::VirtualOutput, None),
            (DirectScanoutStatus::Unconfirmed, None), (DirectScanoutStatus::NoRecentFrames, None),
        ] {
            assert_eq!(feedback.observed_panel_direct(), direct);
            assert_eq!(feedback.is_hardware_direct(), direct == Some(true));
            assert_eq!(effective_framegen_readout(report, feedback, true).contains(t!("Direct scanout observed")), direct == Some(true));
            assert_eq!(effective_framegen_readout(report, feedback, false), t!("Frame generation observed in this launch"));
            assert_eq!(effective_framegen_readout(None, feedback, true), t!("Not confirmed"));
            assert_eq!(layer_readouts(report), ["41.3", "81.7", "13"]);
        }
        let only_native = parse_layer_report(br#"{"app_id":"9","launch_revision":12,"fg_active":false,"native_fps":41.3,"output_fps":81.7}"#, key);
        assert_eq!(layer_readouts(only_native), ["41.3", t!("Not measured"), t!("Not measured")]);
        assert!(!observed_framegen(only_native));
    }

    #[test]
    fn w34_qam_framegen_uses_confirmed_playback_and_separates_request_from_evidence() {
        use super::super::framegen_status::{FrameGenState, parse_layer_report};
        use std::time::SystemTime;

        let launch = (42, 8);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            assert_ne!(
                i18n::tr_for_language(lang, "Frame generation request"),
                i18n::tr_for_language(lang, "Measured frame generation"),
            );
        }
        assert_ne!(framegen_request_row_label(), framegen_row_label());
        assert_ne!(qa_id("perf-framegen"), qa_id("perf-fg-effective"));

        let feedback = DirectScanoutStatus::VirtualOutput;
        let not_measured = t!("Not measured");
        let unconfirmed = t!("Not confirmed");
        let observed = t!("Frame generation observed in this launch");
        for (playback, raw_playing, scoped, silent) in [
            (Playback::Idle, None, false, t!("No active game")),
            (
                Playback::Shortcut { serial: 7, profile: Some(42) },
                None,
                false,
                t!("Running shortcut; frame generation not measured"),
            ),
            (
                Playback::Shortcut { serial: 8, profile: None },
                None,
                false,
                t!("Running shortcut; frame generation not measured"),
            ),
            (
                Playback::Multiple,
                Some(42),
                false,
                t!("No single game confirmed"),
            ),
            (Playback::Steam(42), Some(42), true, unconfirmed),
            (Playback::Steam(42), Some(43), false, unconfirmed),
        ] {
            let key = framegen_steam_launch(playback, raw_playing, launch.1);
            assert_eq!(key, scoped.then_some(launch));
            for requested in [false, true] {
                for (count, age) in [(9, 0), (0, 0), (9, 60)] {
                    let mut snapshot = TelemetrySnapshot::default();
                    snapshot.framegen.launch = Some(launch);
                    if requested {
                        snapshot.framegen.state = FrameGenState::Requested {
                            multiplier: 2,
                            present_mode: None,
                        };
                    }
                    let request = session_framegen_readout(Some(&snapshot.framegen), feedback);
                    assert_eq!(request.contains("2x"), requested);
                    assert!(request.contains(t!("Virtual output; no physical scanout")));

                    let raw = format!(
                        r#"{{"app_id":"42","launch_revision":8,"fg_active":true,"native_fps":40.0,"output_fps":80.0,"actual_gen_frames":{count}}}"#,
                    );
                    snapshot.framegen.report = parse_layer_report(raw.as_bytes(), launch)
                        .map(|r| (now - Duration::from_secs(age), r));
                    assert!(snapshot.framegen.report.is_some());
                    let measured = current_layer_report(Some(&mut snapshot), key, now);
                    let accepted = scoped && age == 0;
                    assert_eq!(measured.is_some(), accepted);
                    assert_eq!(snapshot.framegen.report.is_some(), accepted);
                    assert_eq!(observed_framegen(measured), accepted && count > 0);
                    assert_eq!(
                        playback_framegen_readout(playback, true, measured, feedback, true),
                        if accepted && count > 0 { observed } else { silent },
                    );
                    let [native, output, generated] = layer_readouts(measured);
                    if accepted {
                        assert_eq!((native.as_str(), output.as_str()), ("40.0", "80.0"));
                        assert_eq!(generated, count.to_string());
                    } else {
                        assert_eq!([native, output, generated], [not_measured; 3]);
                    }
                    assert_eq!(
                        playback_framegen_readout(playback, false, measured, feedback, true),
                        t!("Frame generation status unavailable"),
                    );
                    assert_eq!(
                        session_framegen_readout(Some(&snapshot.framegen), feedback),
                        request,
                    );
                }
            }
        }
    }

    #[test]
    fn w32_framegen_reads_output_independently_of_observed_generation() {
        use super::super::framegen_status::{FrameGenState, parse_layer_report};
        use std::time::SystemTime;

        let launch = (42, 8);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let mut snapshot = TelemetrySnapshot::default();
        snapshot.framegen.launch = Some(launch);
        snapshot.framegen.state = FrameGenState::Requested { multiplier: 2, present_mode: None };
        let only_config = current_layer_report(Some(&mut snapshot), Some(launch), now);
        assert_eq!(effective_framegen_readout(only_config, DirectScanoutStatus::Unavailable, true), t!("Not confirmed"));
        assert_eq!(layer_readouts(only_config)[1], t!("Not measured"));

        for (count, observed) in [(0, false), (12, true)] {
            let raw = format!(r#"{{"app_id":"42","launch_revision":8,"fg_active":true,"native_fps":41.3,"output_fps":81.7,"actual_gen_frames":{count}}}"#);
            let report = parse_layer_report(raw.as_bytes(), launch).unwrap();
            snapshot.framegen.report = Some((now, report));
            let live = current_layer_report(Some(&mut snapshot), Some(launch), now);
            assert_eq!(observed_framegen(live), observed);
            assert_eq!(effective_framegen_readout(live, DirectScanoutStatus::Unavailable, true),
                if observed { t!("Frame generation observed in this launch") } else { t!("Not confirmed") });
            let [native, output, generated] = layer_readouts(live);
            assert_eq!((native.as_str(), output.as_str(), generated), ("41.3", "81.7", count.to_string()));
        }

        // Positive generation alone still cannot supply a made-up output FPS.
        let count_only = br#"{"app_id":"42","launch_revision":8,"fg_active":true,"actual_gen_frames":3}"#;
        let report = parse_layer_report(count_only, launch).unwrap();
        snapshot.framegen.report = Some((now, report));
        let live = current_layer_report(Some(&mut snapshot), Some(launch), now);
        assert!(observed_framegen(live));
        assert_eq!(layer_readouts(live)[1], t!("Not measured"));

        for (target, sampled_at) in [
            (None, now),
            (Some((42, 9)), now),
            (Some((43, 8)), now),
            (Some(launch), now - Duration::from_secs(60)),
        ] {
            snapshot.framegen.report = Some((sampled_at, report));
            let dropped = current_layer_report(Some(&mut snapshot), target, now);
            assert!(!observed_framegen(dropped));
            assert_eq!(layer_readouts(dropped)[1], t!("Not measured"));
            assert!(current_layer_report(Some(&mut snapshot), Some(launch), sampled_at).is_none());
        }
    }

    fn w38_fg_key() -> QamFrameGenKey {
        QamFrameGenKey {
            owner: 11, login_epoch: 7, launch: (42, 8), viewport: egui::ViewportId::ROOT,
            configure: 5, page: 3,
        }
    }

    fn w38_fg_sample(
        key: QamFrameGenKey, stamp: std::time::SystemTime, count: u64, legacy: bool, bypass: bool,
    ) -> TelemetrySnapshot {
        use super::super::framegen_status::{FrameGenState, parse_layer_report};
        let revision = if legacy { String::new() } else { format!(r#","launch_revision":{}"#, key.launch.1) };
        let raw = format!(r#"{{"app_id":"{}"{revision},"fg_active":true,"passthrough_active":{bypass},"native_fps":41.3,"output_fps":81.7,"actual_gen_frames":{count}}}"#, key.launch.0);
        let mut snap = TelemetrySnapshot::default();
        snap.framegen.launch = Some(key.launch);
        snap.framegen.state = FrameGenState::Requested { multiplier: 2, present_mode: None };
        snap.framegen.report = parse_layer_report(raw.as_bytes(), key.launch).map(|report| (stamp, report));
        assert!(snap.framegen.report.is_some());
        snap
    }

    #[test]
    fn w38_qam_reopen_and_same_app_relaunch_revoke_old_samples() {
        let mut panel = Panel::default();
        let key = w38_fg_key();
        let reopened = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let sec = Duration::from_secs(1);
        let new_sample = reopened + sec;

        panel.observe_framegen_visit(Some(key), 1, reopened);
        for (stamp, legacy) in [(reopened - sec, false), (reopened, false), (new_sample, true)] {
            panel.snapshot = Some(w38_fg_sample(key, stamp, 82, legacy, false));
            assert!(panel.qam_framegen_report(new_sample).is_none());
            assert!(panel.snapshot.as_ref().unwrap().framegen.report.is_none());
        }

        panel.snapshot = Some(w38_fg_sample(key, new_sample, 83, false, false));
        let accepted = panel.qam_framegen_report(new_sample).unwrap();
        assert_eq!((accepted.native_mfps, accepted.output_mfps, accepted.generated_count), (Some(41300), Some(81700), None));
        panel.observe_framegen_visit(Some(key), 2, new_sample);
        panel.snapshot = Some(w38_fg_sample(key, new_sample + sec, 87, false, false));
        assert_eq!(panel.qam_framegen_report(new_sample + sec).unwrap().generated_count, Some(87));

        panel.leave();
        assert!(panel.snapshot.is_none());
        assert!(panel.last_updated.is_none());
        assert!(panel.qam_framegen_report(new_sample + sec).is_none());

        let next = new_sample + sec;
        panel.observe_framegen_visit(Some(key), 3, next);
        panel.snapshot = Some(w38_fg_sample(key, next, 87, false, false));
        assert!(panel.qam_framegen_report(next).is_none());

        let replacement = QamFrameGenKey { launch: (key.launch.0, key.launch.1 + 1), ..key };
        panel.observe_framegen_visit(Some(replacement), 4, next);
        panel.snapshot = Some(w38_fg_sample(key, next + sec, 99, false, false));
        assert!(panel.qam_framegen_report(next + sec).is_none());
        panel.snapshot = Some(w38_fg_sample(replacement, next + sec, 5, false, false));
        let first = panel.qam_framegen_report(next + sec).unwrap();
        assert!(!observed_framegen(Some(first)));
        assert_eq!(first.output_mfps, Some(81700));
        assert!(session_framegen_readout(panel.snapshot.as_ref().map(|s| &s.framegen),
            DirectScanoutStatus::Unavailable).contains("2x"));
    }

    #[test]
    fn m49u_launcher_interlude_retires_ready_game_timing_before_poll_and_same_app_relaunch() {
        use super::super::framegen_status::TIMING_SAMPLE_KEY;
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let data_id = egui::Id::unique(TIMING_SAMPLE_KEY);
        let wall = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let now = Instant::now();
        let step = Duration::from_millis(10);
        let owner = w38_fg_key();
        let mut panel = Panel::default();
        panel.observe_readback_owner(Some((owner.owner, owner.login_epoch)));
        panel.observe_playing_at(Some(owner.launch.0), owner.launch.1, now, wall);
        panel.observe_framegen_visit(Some(owner), 1, wall);

        let old = TelemetrySnapshot {
            display: DisplayTelemetry {
                topology: DisplayTopology::Internal { refresh_mhz: Some(120_000) },
                ..Default::default()
            },
            ..Default::default()
        };
        panel.snapshot = Some(old.clone());
        panel.last_updated = Some(now);
        let timing = panel.timing_sample(&old, now, true).unwrap();
        assert_eq!((timing.app, timing.revision, timing.refresh_mhz),
            (Some(owner.launch.0), owner.launch.1, Some(120_000)));
        panel.publish_timing(&ctx, Some(timing));
        assert_eq!(ctx.data(|d| d.get_temp::<TimingSample>(data_id)), Some(timing));

        // The old game worker already completed. The launcher edge must
        // retire it and its published evidence before the next poll.
        let (tx, rx) = oneshot::channel();
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        assert!(tx.send(old).is_ok());
        panel.observe_playing_at(None, owner.launch.1 + 1, now + step, wall + step);
        assert!(panel.pending.is_none());
        assert!(panel.snapshot.is_none() && panel.last_updated.is_none());
        assert!(panel.timing_sample(&TelemetrySnapshot::default(), now + step, true).is_none());
        assert!(ctx.data(|d| d.get_temp::<TimingSample>(data_id)).is_none());

        let next = QamFrameGenKey { launch: (owner.launch.0, owner.launch.1 + 2), ..owner };
        panel.observe_playing_at(Some(next.launch.0), next.launch.1, now + 2*step, wall + 2*step);
        panel.observe_framegen_visit(Some(next), 3, wall + 2*step);
        assert!(panel.timing_sample(&TelemetrySnapshot::default(), now + 2*step, true).is_none());
        let fresh = TelemetrySnapshot::default();
        panel.snapshot = Some(fresh.clone());
        panel.last_updated = Some(now + 3*step);
        let timing = panel.timing_sample(&fresh, now + 3*step, true).unwrap();
        assert_eq!((timing.app, timing.revision, timing.refresh_mhz, timing.direct),
            (Some(next.launch.0), next.launch.1, None, false));
        panel.publish_timing(&ctx, Some(timing));
        let expired = panel.timing_sample(&fresh, now + 3*step + STATUS_MAX_AGE, true);
        assert!(expired.is_none(), "a missing refresh rate never becomes a measured value");
        panel.publish_timing(&ctx, expired);
        assert!(ctx.data(|d| d.get_temp::<TimingSample>(data_id)).is_none());
    }

    #[test]
    fn w38_qam_counter_requires_recent_distinct_growth_not_a_requested_multiplier() {
        let mut panel = Panel::default();
        let key = w38_fg_key();
        let start = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let mono = Instant::now();
        panel.observe_framegen_visit(Some(key), 1, start);
        // Delivery time drives both clocks. A late producer stamp is not
        // a rollback of either clock, and a redraw isn't a distinct sample.
        for (tick, offset, count, bypass, expected) in [
            (1, 1, 900, false, None),      // A positive first total is just a baseline.
            (1, 1, 901, false, None),      // Equal-stamp conflict retires that baseline.
            (2, 1, 900, false, None),      // Rereading the original stamp cannot revive it.
            (2, 2, 904, false, None),      // First clean stamp after the conflict rebaselines.
            (3, 3, 905, false, Some(905)),
            (3, 3, 905, false, Some(905)), // Redraw emits no new receipt.
            (4, 4, 905, false, None),      // Same total in a new sample stops the claim.
            (5, 5, 906, false, Some(906)),
            (5, 4, 950, false, None),      // Out-of-order data cannot extend the claim.
            (6, 6, 905, false, None),      // First good sample after the late report.
            (7, 7, 907, false, Some(907)),
            (8, 8, 2, false, None),        // A real counter reset withdraws the claim.
            (9, 9, 4, false, Some(4)),
            (10, 10, 999, true, None),     // Bypass also retires the baseline.
            (11, 11, 999, false, None),
            (12, 12, 1000, false, Some(1000)),
            (18, 18, 1001, false, None),   // An old baseline cannot prove current activity.
        ] {
            let stamp = start + Duration::from_secs(offset);
            let elapsed = Duration::from_secs(tick);
            panel.snapshot = Some(w38_fg_sample(key, stamp, count, false, bypass));
            let report = panel.qam_framegen_report_at(start + elapsed, mono + elapsed)
                .map(|(report, _)| report);
            if (offset, count) == (4, 950) {
                // A regressed report no longer lends its rates either.
                assert!(report.is_none());
                continue;
            }
            let report = report.unwrap();
            assert_eq!(report.native_mfps, Some(41300));
            assert_eq!(report.generated_count, expected, "sample {offset}/{count}");
            assert_eq!(observed_framegen(Some(report)), expected.is_some());
        }
        let expired = Duration::from_secs(24);
        assert!(panel.qam_framegen_report_at(start + expired, mono + expired).is_none());
        assert!(panel.snapshot.as_ref().unwrap().framegen.report.is_none());
    }

    #[test]
    fn w52_qam_expiry_wakes_during_refresh_and_a_reread_cannot_renew_it() {
        let mut panel = Panel::default();
        let key = w38_fg_key();
        let mono = Instant::now();
        let stamp = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let sec = Duration::from_secs(1);
        panel.observe_framegen_visit(Some(key), 1, stamp - sec);
        panel.lifecycle = Lifecycle::Refreshing;
        panel.snapshot = Some(w38_fg_sample(key, stamp, 900, false, false));
        let (first, deadline) = panel.qam_framegen_report_at(stamp + 4 * sec, mono).unwrap();
        assert_eq!((first.native_mfps, first.output_mfps, first.generated_count),
            (Some(41300), Some(81700), None));
        assert_eq!(deadline, mono + sec);
        assert_eq!(panel.next_repaint_delay(mono, false, false, true, Some(deadline)), Some(sec));
        assert_eq!(panel.next_repaint_delay(mono, false, false, false, Some(deadline)), None);

        // Same producer file returned by a new worker after a backward wall
        // step. Its clocks cannot renew the first visit-local deadline.
        panel.snapshot = Some(w38_fg_sample(key, stamp, 900, false, false));
        let (_, reread_deadline) = panel.qam_framegen_report_at(stamp + sec, mono).unwrap();
        assert_eq!(reread_deadline, deadline);
        assert!(panel.qam_framegen_report_at(stamp + sec, mono + sec).is_none());
        assert_eq!(panel.next_repaint_delay(mono + sec, false, false, true, None), None);
        panel.snapshot = Some(w38_fg_sample(key, stamp, 900, false, false));
        assert!(panel.qam_framegen_report_at(stamp + sec, mono + sec).is_none());

        let fresh = stamp + sec;
        panel.snapshot = Some(w38_fg_sample(key, fresh, 905, false, false));
        let (first_new, _) = panel.qam_framegen_report_at(fresh, mono + sec).unwrap();
        assert_eq!((first_new.output_mfps, first_new.generated_count), (Some(81700), None));
        let later = fresh + sec;
        panel.snapshot = Some(w38_fg_sample(key, later, 909, false, false));
        let (increment, _) = panel.qam_framegen_report_at(later, mono + 2 * sec).unwrap();
        assert_eq!(increment.generated_count, Some(909));
    }

    #[test]
    fn w52_closed_telemetry_and_owner_change_revoke_old_readback_not_refresh_it() {
        let ctx=egui::Context::default();
        let rt=tokio::runtime::Builder::new_current_thread().build().unwrap();
        let now=Instant::now();
        let mut panel=Panel::default();
        panel.observe_readback_owner(Some((7,8)));
        panel.snapshot=Some(TelemetrySnapshot::default());
        panel.profile_readout=Some((ProfileSource::Override,ReadbackTier::Performance));
        panel.last_updated=Some(now);
        let sample=TimingSample{app:Some(42),revision:5,direct:true,refresh_mhz:Some(120000),sampled_at:Some(now)};
        panel.publish_timing(&ctx,Some(sample));
        panel.lifecycle=Lifecycle::Refreshing;
        assert!(panel.snapshot_is_current(now));
        assert_eq!(panel.next_repaint_delay(now,false,false,true,None),Some(STATUS_MAX_AGE));
        assert!(!panel.snapshot_is_current(now+STATUS_MAX_AGE));
        let (tx,rx)=oneshot::channel();
        drop(tx);
        panel.pending=Some((rx,rt.spawn(std::future::pending::<()>())));
        panel.poll_pending(now+STATUS_MAX_AGE);
        assert!(panel.snapshot.is_none() && panel.profile_readout.is_none());
        assert!(!panel.snapshot_is_current(now+STATUS_MAX_AGE));
        assert!(ctx.data(|d|d.get_temp::<TimingSample>(
            egui::Id::unique(super::super::framegen_status::TIMING_SAMPLE_KEY))).is_none());
        panel.snapshot=Some(TelemetrySnapshot::default());
        panel.profile_readout=Some((ProfileSource::Override,ReadbackTier::Performance));
        panel.publish_timing(&ctx,Some(sample));
        panel.observe_readback_owner(Some((7,9)));
        assert!(panel.snapshot.is_none() && panel.profile_readout.is_none());
        assert!(panel.timing_published.is_none());
        panel.last_updated = Some(now);
        panel.lifecycle = Lifecycle::Refreshing;
        let thermal = ThermalTelemetry { cpu_tenths_c: Some(483), gpu_tenths_c: Some(524) };
        panel.snapshot = Some(TelemetrySnapshot {
            thermals: thermal, thermal_observed_at: Some(now), ..Default::default()
        });
        // Keep a real pending receiver open across the exact expiry. Polling
        // it neither withdraws the independent old receipt early nor retimes it.
        let (tx, rx) = oneshot::channel();
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        let before = now + STATUS_MAX_AGE - Duration::from_millis(1);
        panel.poll_pending(before);
        assert_eq!(panel.thermal_readback_at(before), Some((thermal, Duration::from_millis(1))));
        assert_eq!(panel.next_repaint_delay(before,false,false,true,None), Some(Duration::from_millis(1)));
        let expired = now + STATUS_MAX_AGE;
        panel.poll_pending(expired);
        assert!(panel.pending.is_some());
        assert_eq!(panel.thermal_readback_at(expired), None);
        // Late arrival updates the normal receiver clock, not the actual
        // thermal timestamp; even a freshly published snapshot stays unknown.
        assert!(tx.send(TelemetrySnapshot {
            thermals: thermal, thermal_observed_at: Some(now), ..Default::default()
        }).is_ok());
        panel.poll_pending(expired + Duration::from_secs(1));
        assert!(panel.snapshot_is_current(expired + Duration::from_secs(1)));
        assert_eq!(panel.thermal_readback_at(expired + Duration::from_secs(1)), None);
        assert!(panel.thermal_readback_at(now - Duration::from_millis(1)).is_none());
        // Both domains are independent inside one fresh collection; do not
        // fill a missing side using the old snapshot.
        for fresh in [ThermalTelemetry { cpu_tenths_c: Some(491), gpu_tenths_c: None },
            ThermalTelemetry { cpu_tenths_c: None, gpu_tenths_c: Some(531) }, thermal] {
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(TelemetrySnapshot {
                thermals: fresh, thermal_observed_at: Some(expired), ..Default::default()
            }).is_ok());
            panel.poll_pending(expired + Duration::from_secs(1));
            assert_eq!(panel.thermal_readback_at(expired + Duration::from_secs(1)),
                Some((fresh, STATUS_MAX_AGE - Duration::from_secs(1))));
        }
        // Display/sample freshness is independent of the receiver's clock.
        panel.last_updated = None;
        assert_eq!(panel.thermal_readback_at(expired + Duration::from_secs(1)),
            Some((thermal, STATUS_MAX_AGE - Duration::from_secs(1))));
        let (tx, rx) = oneshot::channel();
        drop(tx);
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        panel.poll_pending(expired + Duration::from_secs(2));
        assert_eq!(panel.thermal_readback_at(expired + Duration::from_secs(2)), None);
        for (values, sample_at) in [(thermal, None), (thermal, Some(expired + Duration::from_secs(3))),
            (ThermalTelemetry::default(), Some(expired + Duration::from_secs(2)))] {
            let at = expired + Duration::from_secs(2);
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(TelemetrySnapshot { thermals: values, thermal_observed_at: sample_at,
                battery: BatteryTelemetry { percent: Some(58), ..Default::default() },
                ..Default::default() }).is_ok());
            panel.poll_pending(at);
            assert_eq!(panel.thermal_readback_at(at), None);
            assert_eq!(panel.snapshot.as_ref().unwrap().battery.percent, Some(58));
        }
    }

    #[test]
    fn w52_lsfg_rotation_qam_verified_output_rolls_pending_data_even_without_new_configure() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let start = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let sec = Duration::from_secs(1);
        let now = Instant::now();
        let key = w38_fg_key();
        let old = QamOutputStamp { connection: 2, output: 3, resource: 4 };
        for replacement in [
            QamOutputStamp { connection: 5, ..old },
            QamOutputStamp { output: 6, ..old },
            QamOutputStamp { resource: 7, ..old },
        ] {
            let mut panel = Panel::default();
            panel.observe_framegen_visit(Some(key), 1, start);
            panel.observe_framegen_output(QamOutputEvidence::Verified(old), start, now);
            panel.snapshot = Some(w38_fg_sample(key, start + sec, 100, false, false));
            assert_eq!(panel.qam_framegen_report_at(start + sec, now).unwrap().0.generated_count, None);
            let latest = start + 2 * sec;
            panel.snapshot = Some(w38_fg_sample(key, latest, 101, false, false));
            assert_eq!(panel.qam_framegen_report_at(latest, now).unwrap().0.generated_count, Some(101));
            panel.snapshot.as_mut().unwrap().display.topology = DisplayTopology::Internal { refresh_mhz: Some(120_000) };
            panel.snapshot.as_mut().unwrap().battery.percent = Some(58);
            panel.last_updated = Some(now);
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(w38_fg_sample(key, latest, 999, false, false)).is_ok());

            panel.observe_framegen_output(QamOutputEvidence::Checking, latest, now);
            panel.observe_framegen_output(QamOutputEvidence::Verified(old), latest, now);
            assert!(panel.pending.is_some());
            panel.observe_framegen_output(QamOutputEvidence::Verified(replacement), start + sec, now); // wall moves backwards
            panel.poll_pending(now);
            assert!(panel.pending.is_none());
            assert!(panel.last_updated.is_none());
            assert_eq!(panel.framegen_visit.as_ref().unwrap().since, latest);
            let snapshot = panel.snapshot.as_ref().unwrap();
            assert!(snapshot.framegen.report.is_none());
            assert_eq!(snapshot.display.topology, DisplayTopology::Unknown);
            assert_eq!(snapshot.battery.percent, Some(58));

            panel.snapshot = Some(w38_fg_sample(key, latest, 999, false, false));
            assert!(panel.qam_framegen_report_at(latest, now).is_none());
            panel.snapshot = Some(w38_fg_sample(key, latest + sec, 1001, false, false));
            assert_eq!(panel.qam_framegen_report_at(latest + sec, now).unwrap().0.generated_count, None);
            panel.snapshot = Some(w38_fg_sample(key, latest + 2 * sec, 1002, false, false));
            assert_eq!(panel.qam_framegen_report_at(latest + 2 * sec, now).unwrap().0.generated_count, Some(1002));
        }
    }


    // A synthetic producer record takes the same parser and monotonic seal used
    // by the Linux layer reader. No device, service or filesystem is sampled.
    fn w53_qam_sample(
        key: QamFrameGenKey, stamp: std::time::SystemTime, sampled: Instant,
        count: Option<u64>, legacy: bool,
    ) -> TelemetrySnapshot {
        w53_qam_values(key, stamp, sampled, count, legacy, r#","native_fps":40,"output_fps":80"#)
    }

    fn w53_qam_values(
        key: QamFrameGenKey, stamp: std::time::SystemTime, sampled: Instant,
        count: Option<u64>, legacy: bool, rates: &str,
    ) -> TelemetrySnapshot {
        use super::super::framegen_status::{FrameGenState, parse_layer_report};
        let revision = if legacy { String::new() } else { format!(r#","launch_revision":{}"#, key.launch.1) };
        let total = count.map_or_else(String::new, |n| format!(r#","actual_gen_frames":{n}"#));
        let raw = format!(r#"{{"app_id":"{}"{revision},"fg_active":true{rates}{total}}}"#, key.launch.0);
        let report = parse_layer_report(raw.as_bytes(), key.launch).unwrap().seal_sample(stamp, stamp, sampled).unwrap();
        let mut snap = TelemetrySnapshot::default();
        snap.framegen.state = FrameGenState::Requested { multiplier: 2, present_mode: None };
        snap.framegen.launch = Some(key.launch);
        snap.framegen.report = Some((stamp, report));
        snap
    }

    #[test]
    fn w53_qam_framegen_output_loss_retires_old_sample_before_pending_poll() {
        use QamOutputEvidence::{Checking, Pending, Unavailable, Verified};
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let key = w38_fg_key();
        let w = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let t = Instant::now();
        let s = Duration::from_secs(1);
        let a = QamOutputStamp { connection: 2, output: 3, resource: 4 };
        let b = QamOutputStamp { resource: 5, ..a };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use crate::odin_sway::game_scaling::{Mode, Status, Ticket};
            let ticket = Ticket { connection_generation: a.connection, output_generation: a.output,
                resource_generation: a.resource, seq: 7 };
            assert!(matches!(qam_output_evidence(Status::Ready(ticket)), Verified(v) if v == a));
            assert!(matches!(qam_output_evidence(Status::Pending { ticket, mode: Mode::Fit }), Pending(v) if v == a));
            assert!(matches!(qam_output_evidence(Status::Checking), Checking));
            assert!(matches!(qam_output_evidence(Status::ProviderUnavailable), Unavailable));
        }
        for next in [a, b] {
            let mut panel = Panel::default();
            panel.observe_framegen_visit(Some(key), 1, w);
            panel.poll_with_native_output(Verified(a), w, t);
            panel.snapshot = Some(w53_qam_sample(key, w + s, t + s, Some(7), false));
            let baseline = panel.qam_framegen_report_at(w + s, t + s).unwrap().0;
            assert_eq!((baseline.native_mfps, baseline.output_mfps, baseline.generated_count), (Some(40_000), Some(80_000), None));
            // A busy lock or an ordinary edit retaining its proven owner is not a revocation.
            panel.poll_with_native_output(Checking, w + s, t + s);
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            let mut current = w53_qam_sample(key, w + 2*s, t + 2*s, Some(8), false);
            current.battery.percent = Some(58);
            current.scanout = DirectScanoutStatus::HardwareDirect {
                rotation_mask: 8, buffer: [1920, 1080], destination: [1080, 1920],
            };
            assert!(tx.send(current).is_ok());
            panel.poll_with_native_output(Pending(a), w + 2*s, t + 2*s);
            assert_eq!(panel.qam_framegen_report_at(w + 2*s, t + 2*s).unwrap().0.generated_count, Some(8));
            assert!(panel.snapshot.as_ref().unwrap().scanout.is_hardware_direct());

            // The old worker has already sent this completion before the loss.
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(w53_qam_sample(key, w + 3*s, t + 3*s, Some(999), false)).is_ok());
            panel.poll_with_native_output(Unavailable, w + 3*s, t + 3*s);
            assert!(panel.pending.is_none() && panel.qam_framegen_report_at(w + 3*s, t + 3*s).is_none());
            let snap = panel.snapshot.as_ref().unwrap();
            assert_eq!(snap.battery.percent, Some(58), "the old receiver was not polled");
            assert_eq!(snap.scanout, DirectScanoutStatus::Unconfirmed);
            assert!(snap.framegen.report.is_none() && panel.snapshot_is_current(t + 3*s));
            assert!(matches!(snap.framegen.state, super::super::framegen_status::FrameGenState::Requested { multiplier: 2, .. }));

            panel.poll_with_native_output(Pending(next), w + 4*s, t + 4*s);
            panel.snapshot = Some(w53_qam_sample(key, w + 4*s, t + 4*s, Some(999), false));
            assert!(panel.qam_framegen_report_at(w + 4*s, t + 4*s).is_none(), "pending cannot reacquire a lost output");
            let (late, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            panel.poll_with_native_output(Verified(next), w + 5*s, t + 5*s);
            assert!(late.send(w53_qam_sample(key, w + 4*s, t + 4*s, Some(999), false)).is_err());
            panel.snapshot = Some(w53_qam_sample(key, w + 5*s, t + 5*s, Some(999), false));
            assert!(panel.qam_framegen_report_at(w + 5*s, t + 5*s).is_none(), "equality at reacquisition is not a sample");
            // A plausible file stamp cannot rescue a pre-boundary worker seal.
            panel.snapshot = Some(w53_qam_sample(key, w + 6*s, t + 4*s, Some(999), false));
            assert!(panel.qam_framegen_report_at(w + 6*s, t + 6*s).is_none());
            assert!(panel.snapshot.as_ref().unwrap().framegen.report.is_none());
            panel.snapshot = Some(w53_qam_sample(key, w + 6*s, t + 6*s, Some(999), false));
            assert!(panel.qam_framegen_report_at(w + 6*s, t + 6*s).is_none(), "resealing a known old stamp cannot revive it");
            panel.snapshot = Some(w53_qam_sample(key, w + 7*s, t + 7*s, Some(17), false));
            let fresh = panel.qam_framegen_report_at(w + 7*s, t + 7*s).unwrap().0;
            assert_eq!((fresh.native_mfps, fresh.output_mfps, fresh.generated_count), (Some(40_000), Some(80_000), None));
            panel.snapshot = Some(w53_qam_sample(key, w + 8*s, t + 8*s, Some(18), false));
            assert_eq!(panel.qam_framegen_report_at(w + 8*s, t + 8*s).unwrap().0.generated_count, Some(18));
        }

        // Without prior native proof, exact-launch LSFG reports remain independent.
        let mut unbound = Panel::default();
        unbound.observe_framegen_visit(Some(key), 1, w);
        unbound.poll_with_native_output(Unavailable, w, t);
        unbound.poll_with_native_output(Pending(a), w + s, t + s);
        unbound.snapshot = Some(w53_qam_sample(key, w + s, t + s, Some(0), false));
        let zero = unbound.qam_framegen_report_at(w + s, t + s).unwrap().0;
        assert_eq!((zero.output_mfps, zero.generated_count), (Some(80_000), Some(0)));
    }

    #[test]
    fn w53_qam_framegen_wall_setback_recovers_in_same_verified_visit() {
        use QamOutputEvidence::Verified;
        let key = w38_fg_key();
        let output = QamOutputStamp { connection: 2, output: 3, resource: 4 };
        let w = |seconds| std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        let t = Instant::now();
        let s = Duration::from_secs(1);
        let mut panel = Panel::default();
        panel.observe_framegen_visit(Some(key), 1, w(1000));
        panel.poll_with_native_output(Verified(output), w(1000), t);
        for (dt, count, expected) in [(1, 41, None), (2, 42, Some(42))] {
            let mono = t + dt * s;
            panel.snapshot = Some(w53_qam_sample(key, w(1000 + u64::from(dt)), mono, Some(count), false));
            assert_eq!(panel.qam_framegen_report_at(w(1000 + u64::from(dt)), mono).unwrap().0.generated_count, expected);
        }
        panel.last_updated = Some(t + 2*s);
        panel.last_refresh_start = Some(t + 2*s);
        panel.snapshot.as_mut().unwrap().battery.percent = Some(61);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (tx, rx) = oneshot::channel();
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        assert!(tx.send(w53_qam_sample(key, w(1002), t + 2*s, Some(999), false)).is_ok());

        // No Configure/launch/output change. Clock detection must run before polling.
        panel.observe_framegen_visit(Some(key), 2, w(700));
        panel.poll_with_native_output(Verified(output), w(700), t + 3*s);
        assert!(panel.pending.is_none() && panel.qam_framegen_report_at(w(700), t + 3*s).is_none());
        assert_eq!(panel.snapshot.as_ref().unwrap().battery.percent, Some(61));
        assert_eq!(panel.framegen_visit.as_ref().unwrap().since, w(700));
        assert!(!panel.should_start_refresh(t + 3*s, false, false));
        assert!(panel.should_start_refresh(t + 2*s + REFRESH_INTERVAL, false, false));

        // Future old file, unversioned file and wrong game are never evidence.
        let other = QamFrameGenKey { launch: (key.launch.0 + 1, key.launch.1), ..key };
        for (k, stamp, legacy) in [(key, 1002, false), (key, 701, true), (other, 701, false)] {
            panel.snapshot = Some(w53_qam_sample(k, w(stamp), t + 4*s, Some(999), legacy));
            assert!(panel.qam_framegen_report_at(w(701), t + 4*s).is_none());
        }
        panel.snapshot = Some(w53_qam_sample(key, w(701), t + 4*s, Some(10), false));
        assert!(panel.qam_framegen_report_at(w(701), t + 4*s).is_none(), "new epoch baseline only");
        panel.snapshot = Some(w53_qam_sample(key, w(701), t + 5*s, Some(10), false));
        assert!(panel.qam_framegen_report_at(w(701), t + 5*s).is_none(), "new seal on same stamp is not progression");
        panel.snapshot = Some(w53_qam_sample(key, w(702), t + 5*s, Some(11), false));
        let recovered = panel.qam_framegen_report_at(w(702), t + 5*s).unwrap().0;
        assert_eq!((recovered.native_mfps, recovered.output_mfps, recovered.generated_count), (Some(40_000), Some(80_000), Some(11)));
        // A small wall correction relative to monotonic time is not a new epoch.
        panel.poll_with_native_output(Verified(output), w(703), t + 6*s);
        let (_, deadline) = panel.qam_framegen_report_at(w(703), t + 6*s).unwrap();
        panel.poll_with_native_output(Verified(output), w(702), t + 7*s);
        assert_eq!(panel.framegen_visit.as_ref().unwrap().since, w(700));
        let (jitter, still_until) = panel.qam_framegen_report_at(w(702), t + 7*s).unwrap();
        assert_eq!((jitter.generated_count, still_until), (Some(11), deadline));
        for (stamp, dt, count, fields, native, out) in [
            (703, 8, Some(0), r#","native_fps":0"#, Some(0), None),
            (704, 9, None, r#","output_fps":0"#, None, Some(0)),
        ] {
            panel.snapshot = Some(w53_qam_values(key, w(stamp), t + dt*s, count, false, fields));
            let report = panel.qam_framegen_report_at(w(stamp), t + dt*s).unwrap().0;
            assert_eq!((report.native_mfps, report.output_mfps, report.generated_count), (native, out, count));
        }

        // Even after wall time catches up, neither accepted old stamp can become
        // the first member of a fresh recovery pair, even in a newly sealed read.
        for stamp in [1001, 1002] {
            let mono = t + (stamp - 700) as u32 * s;
            panel.snapshot = Some(w53_qam_sample(key, w(stamp), mono, Some(999), false));
            assert!(panel.qam_framegen_report_at(w(stamp), mono).is_none());
        }
        panel.snapshot = Some(w53_qam_sample(key, w(1003), t + 303*s, Some(18), false));
        assert!(panel.qam_framegen_report_at(w(1003), t + 303*s).is_none(), "replayed stamp was not a baseline");
        panel.snapshot = Some(w53_qam_sample(key, w(1004), t + 304*s, Some(19), false));
        assert_eq!(panel.qam_framegen_report_at(w(1004), t + 304*s).unwrap().0.generated_count, Some(19));
        panel.observe_framegen_visit(Some(other), 3, w(1004));
        panel.snapshot = Some(w53_qam_sample(key, w(1005), t + 305*s, Some(999), false));
        assert!(panel.qam_framegen_report_at(w(1005), t + 305*s).is_none());
        panel.snapshot = Some(w53_qam_sample(other, w(1005), t + 305*s, Some(0), false));
        assert_eq!(panel.qam_framegen_report_at(w(1005), t + 305*s).unwrap().0.generated_count, Some(0));
    }

    #[test]
    fn w38_qam_revokes_ready_receivers_on_scope_loss_and_frame_gap() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut panel = Panel::default();
        let key = w38_fg_key();
        let wall = std::time::UNIX_EPOCH + Duration::from_secs(100);
        for (frame, next) in [
            (2, None),
            (2, Some(QamFrameGenKey { owner: 12, ..key })),
            (2, Some(QamFrameGenKey { login_epoch: 8, ..key })),
            (2, Some(QamFrameGenKey { configure: 6, ..key })),
            (2, Some(QamFrameGenKey { page: 4, ..key })),
            (3, Some(key)),
        ] {
            panel.leave();
            panel.observe_framegen_visit(Some(key), 1, wall);
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(TelemetrySnapshot::default()).is_ok());
            panel.snapshot = Some(TelemetrySnapshot::default());
            panel.last_updated = Some(Instant::now());
            panel.observe_framegen_visit(next, frame, wall + Duration::from_secs(1));
            panel.poll_pending(Instant::now());
            assert!(panel.pending.is_none());
            assert!(panel.snapshot.is_none());
            assert!(panel.last_updated.is_none());
        }
    }

    #[test]
    fn telemetry_snapshot_integrates_readonly_framegen_status_and_direct_scanout_guard() {
        use super::super::framegen_status::{FrameGenEnv, FrameGenState, detect_framegen_from};
        let isolated = collect_snapshot_blocking(true, None, None);
        assert_eq!(isolated.framegen, FrameGenSnapshot::default());
        assert_eq!(isolated.framegen.report, None);
        let cfg = FrameGenEnv { enable_lsfg_vk: Some("1".into()), ..Default::default() };
        let requested = detect_framegen_from(true, true, &cfg);
        assert!(matches!(requested.state, FrameGenState::Requested { multiplier: 2, .. }));
        assert!(format_framegen_summary(&requested).contains("2x"));
        assert_eq!(requested.report, None);
        assert_eq!(format_scanout_hint(&requested, true, false), t!("Direct scanout observed"));
        assert_eq!(format_scanout_hint(&requested, false, true), t!("Virtual output; no physical scanout"));
    }

    #[test]
    fn virtual_outputs_headless_nested_and_kwin_virtual_are_labeled_as_virtual_not_direct_scanout() {
        // Headless Sway, nested Wayland/X11 Sway, and KWin virtual sessions are detected as virtual.
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            wlr_backends: Some("headless"),
            ..Default::default()
        }));
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            wlr_backends: Some("drm,wayland"),
            ..Default::default()
        }));
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            wlr_backends: Some("x11"),
            ..Default::default()
        }));
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            kwin_wayland_no_drm: Some("1"),
            ..Default::default()
        }));
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            qt_qpa_platform: Some("offscreen"),
            ..Default::default()
        }));
        assert!(detect_virtual_output_env(&VirtualOutputEnv {
            wayland_display: Some("kwin-virtual-0"),
            ..Default::default()
        }));
        assert!(!detect_virtual_output_env(&VirtualOutputEnv {
            wlr_backends: Some("drm,libinput"),
            wayland_display: Some("wayland-1"),
            ..Default::default()
        }));

        // DRM virtual/headless/nested connectors classify as DisplayTopology::Virtual.
        for conn in ["card0-Virtual-1", "card0-HEADLESS-1", "card0-WL-1"] {
            let topo = classify_drm_connectors([DrmConnector {
                name: conn,
                connected: true,
                enabled: Some(true),
            }]);
            assert_eq!(topo, DisplayTopology::Virtual, "{conn}");
        }

        // Sway/KWin virtual connector names force Virtual topology when no physical output is active.
        for conn in ["HEADLESS-1", "WL-1", "X11-1", "Virtual-1", "KWin-Virtual-1"] {
            let disp = merge_sway_display(
                DisplayTelemetry::default(),
                false,
                false,
                false,
                Some(conn),
                Some(60_000),
                None,
            );
            assert_eq!(disp.topology, DisplayTopology::Virtual, "{conn}");
        }

        // Virtual output status never reports hardware direct scanout in zh-CN or English.
        assert!(!DirectScanoutStatus::VirtualOutput.is_hardware_direct());
        assert!(DirectScanoutStatus::VirtualOutput.is_virtual());
        assert!(!DirectScanoutStatus::Virtual(48).is_hardware_direct());
        assert!(DirectScanoutStatus::Virtual(48).is_virtual());

        let zh_virt = format_scanout_summary_for_lang(
            DirectScanoutStatus::VirtualOutput,
            i18n::Lang::SimplifiedChinese,
        );
        assert!(zh_virt.contains("虚拟输出"), "{zh_virt}");
        assert!(!zh_virt.contains("硬件直接扫描输出"), "{zh_virt}");

        let zh_virt_frames = format_scanout_summary_for_lang(
            DirectScanoutStatus::Virtual(60),
            i18n::Lang::SimplifiedChinese,
        );
        assert!(zh_virt_frames.contains("虚拟输出"), "{zh_virt_frames}");
        assert!(zh_virt_frames.contains("60"), "{zh_virt_frames}");
    }

    #[test]
    fn explicit_locales_keep_scanout_evidence_separate() {
        use i18n::Lang::*;
        let cases = [
            (English, "Status unknown / no feedback", "Virtual (17 frames)", "Hardware direct scanout", "GPU composite"),
            (SimplifiedChinese, "状态未知/无反馈", "虚拟输出（17 帧 · 非硬件直出）", "硬件直接扫描输出", "GPU 合成"),
            (Spanish, "Estado desconocido / sin información", "Salida virtual (fotogramas: 17; sin salida directa por hardware)", "Salida directa por hardware", "Composición por GPU"),
            (French, "État inconnu / aucun retour", "Sortie virtuelle (images : 17 ; sans affichage direct matériel)", "Affichage direct matériel", "Composition par GPU"),
            (Russian, "Состояние неизвестно / нет данных", "Виртуальный вывод (кадров: 17; без прямого аппаратного вывода)", "Прямой аппаратный вывод", "Композиция на GPU"),
        ];
        for (lang, missing, virtual_frames, direct, gpu) in cases {
            use DirectScanoutStatus::*;
            let line = |status| format_scanout_summary_for_lang(status, lang);
            assert_eq!(line(Unavailable), missing);
            assert_eq!(line(Virtual(17)), virtual_frames);
            assert_ne!(line(Unconfirmed), line(NoRecentFrames));
            assert_ne!(line(VirtualOutput), line(Unavailable));
            let hw = HardwareDirect { rotation_mask: 8, buffer: [1920, 1080], destination: [1080, 1920] };
            assert_eq!(line(hw), format!("{direct} · 1920×1080 → 1080×1920 (270°)"));
            assert_eq!(line(GpuComposite { buffer: [640, 480] }), format!("{gpu} · 640×480"));
            assert!(line(Active { confirmed: 7, frames: 7 }).contains("7/7"));
            assert!(line(Partial { confirmed: 3, frames: 7 }).contains("3/7"));
            assert!(line(Composited { frames: 7 }).contains("0/7"));
            for state in [VirtualOutput, Virtual(17), Unavailable, Unconfirmed, NoRecentFrames] {
                assert!(!state.is_hardware_direct());
            }
        }
    }

    #[test]
    fn missing_drm_or_presentation_feedback_reports_unknown_no_feedback_not_direct_scanout() {
        for status in [
            DirectScanoutStatus::Unavailable,
            DirectScanoutStatus::Unconfirmed,
            DirectScanoutStatus::NoRecentFrames,
        ] {
            assert!(!status.is_hardware_direct(), "{status:?}");
            assert!(status.is_missing_feedback(), "{status:?}");
            let zh = format_scanout_summary_for_lang(status, i18n::Lang::SimplifiedChinese);
            assert!(zh.contains("状态未知/无反馈"), "{status:?} => {zh}");
            assert!(!zh.contains("硬件直接扫描输出"), "{status:?} => {zh}");
        }

        assert_eq!(
            format_scanout_summary_for_lang(
                DirectScanoutStatus::Unavailable,
                i18n::Lang::SimplifiedChinese
            ),
            "状态未知/无反馈"
        );
        let en = format_scanout_summary_for_lang(
            DirectScanoutStatus::Unavailable,
            i18n::Lang::English,
        );
        assert!(en.contains("unknown") && en.contains("no feedback"), "{en}");
        assert!(!en.to_ascii_lowercase().contains("direct scanout"), "{en}");
    }

    #[test]
    fn w53_fg_toggle_triggers_planes_reprobe_and_inactive_fg_clears_output_wait() {
        use super::super::framegen_status::{QamCounterWindow, TIMING_SAMPLE_KEY};
        use QamOutputEvidence::{Unavailable, Verified};

        let key = w38_fg_key();
        let t = Instant::now();
        let w = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let sec = Duration::from_secs(1);
        let topology = DisplayTopology::Internal { refresh_mhz: Some(120_000) };
        let direct = DirectScanoutStatus::HardwareDirect {
            rotation_mask: 8, buffer: [1920, 1080], destination: [1080, 1920],
        };
        let composite = DirectScanoutStatus::GpuComposite { buffer: [1920, 1080] };
        let mut previous = TelemetrySnapshot { scanout: direct, ..Default::default() };
        let mut counter = QamCounterWindow::default();
        for (dt, count, report_fields, reprobe, advancing) in [
            (1, None, "", false, false), // no layer, topology unchanged
            (2, None, r#","native_fps":60,"output_fps":120"#, true, false), // first report, no counter
            (3, Some(7), r#","native_fps":60,"output_fps":120"#, false, false),
            (4, Some(8), r#","native_fps":60,"output_fps":120"#, true, true),
            (5, Some(8), r#","native_fps":60,"output_fps":120,"passthrough_active":true"#, true, false),
            (6, Some(8), r#","native_fps":60,"output_fps":120,"passthrough_active":true"#, false, false),
            (7, Some(9), r#","native_fps":60,"output_fps":120"#, true, false),
            (8, Some(10), r#","native_fps":60,"output_fps":120"#, true, true),
            (9, Some(10), r#","native_fps":0,"output_fps":0"#, true, false),
            (10, None, "", true, false), // layer gone
            (11, None, "", false, false), // inactive refresh budget unchanged
        ] {
            let mut next = if report_fields.is_empty() {
                TelemetrySnapshot::default()
            } else {
                w53_qam_values(key, w + dt*sec, t + dt*sec, count, false, report_fields)
            };
            next.display.topology = topology.clone();
            let report = next.framegen.take_qam_readout_at(key.launch, w, w + dt*sec, t + dt*sec);
            assert_eq!(plan_framegen_planes(false, Some(&topology), previous.plane_layer,
                &mut next, counter, report), reprobe, "sample {dt}");
            assert_eq!(counter.observe(report), advancing, "sample {dt} counter");
            previous = next;
        }

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut panel = Panel::default();
        let ctx = egui::Context::default();
        let a = QamOutputStamp { connection: 2, output: 3, resource: 4 };
        let b = QamOutputStamp { resource: 5, ..a };
        panel.observe_framegen_visit(Some(key), 1, w);
        panel.poll_with_native_output(Verified(a), w, t);
        panel.snapshot = Some(TelemetrySnapshot { scanout: composite, ..Default::default() });
        panel.last_updated = Some(t);
        let (retired, rx) = oneshot::channel();
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        panel.poll_with_native_output(Verified(b), w + sec, t + sec);
        assert!(retired.send(TelemetrySnapshot::default()).is_err(), "old receiver survives output edge");
        assert_eq!(panel.snapshot.as_ref().unwrap().scanout, DirectScanoutStatus::Unconfirmed);
        assert!(panel.output_sample_unproven());

        // Even a plausible scanout value cannot stand in for a current probe.
        // Cover both cached pre-boundary data and an absent receipt.
        for (dt, no_proof) in [(2, Some(t)), (3, None)] {
            let (tx, rx) = oneshot::channel();
            panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
            assert!(tx.send(TelemetrySnapshot { scanout: direct, plane_observed_at: no_proof,
                ..Default::default() }).is_ok());
            panel.poll_with_native_output(Verified(b), w + dt*sec, t + dt*sec);
            let timing = panel.timing_sample(panel.snapshot.as_ref().unwrap(), t + dt*sec, true);
            assert!(timing.is_none());
        }

        let (tx, rx) = oneshot::channel();
        panel.pending = Some((rx, rt.spawn(std::future::pending::<()>())));
        let mut fresh = TelemetrySnapshot { scanout: direct, plane_observed_at: Some(t + 4*sec),
            ..Default::default() };
        fresh.display.topology = topology;
        assert!(tx.send(fresh).is_ok()); // plain scanout receipt, no LSFG report
        panel.poll_with_native_output(Verified(b), w + 4*sec, t + 4*sec);
        assert!(!panel.output_sample_unproven());
        assert!(panel.qam_framegen_report_at(w + 4*sec, t + 4*sec).is_none());
        let timing = panel.timing_sample(panel.snapshot.as_ref().unwrap(), t + 4*sec, true);
        panel.publish_timing(&ctx, timing);
        let published = ctx.data(|d| d.get_temp::<TimingSample>(egui::Id::unique(TIMING_SAMPLE_KEY))).unwrap();
        assert_eq!((published.app, published.revision, published.direct, published.refresh_mhz),
            (Some(key.launch.0), key.launch.1, true, Some(120_000)));

        // A plain output receipt must not let a pre-fence producer recover.
        let stale = w53_qam_sample(key, w + sec, t + 4*sec, Some(999), false).framegen;
        panel.snapshot.as_mut().unwrap().framegen = stale;
        assert!(panel.qam_framegen_report_at(w + 4*sec, t + 4*sec).is_none());
        panel.poll_with_native_output(Unavailable, w + 5*sec, t + 5*sec);
        assert!(panel.output_sample_unproven());
        assert!(ctx.data(|d| d.get_temp::<TimingSample>(egui::Id::unique(TIMING_SAMPLE_KEY))).is_none());
    }

    #[test]
    fn odin3_planes_runs_only_on_open_topology_change_or_explicit_refresh() {
        let internal = DisplayTopology::Internal { refresh_mhz: None };
        let docked = DisplayTopology::DockedExternal {
            connector: Some("DP-1".into()),
            refresh_mhz: None,
        };
        // First open (no previous topology) probes once.
        assert!(should_probe_planes(false, None, &internal));
        // Routine 3-second refresh with unchanged topology skips odin3-planes.
        assert!(!should_probe_planes(false, Some(&internal), &internal));
        // Topology change (e.g. dock plug/unplug) triggers a fresh probe.
        assert!(should_probe_planes(false, Some(&internal), &docked));
        // Explicit user refresh button forces a probe even when topology is unchanged.
        assert!(should_probe_planes(true, Some(&internal), &internal));
    }

    #[test]
    fn build_perf_hud_snapshot_bridges_live_telemetry_and_keeps_native_vs_framegen_separate() {
        let telemetry = TelemetrySnapshot {
            battery: BatteryTelemetry {
                percent: Some(82),
                state: ChargeState::Discharging,
                power_mw: Some(12_400),
                ac_input_mw: None,
                remaining_secs: Some(5_400),
                temp_tenths_c: Some(350),
                fault: false,
                ..Default::default()
            },
            thermals: ThermalTelemetry {
                cpu_tenths_c: Some(645),
                gpu_tenths_c: Some(612),
            },
            scanout: DirectScanoutStatus::Active {
                confirmed: 120,
                frames: 120,
            },
            ..Default::default()
        };
        let snap = build_perf_hud_snapshot(&telemetry, Some(59.8), Some(119.6), Some(16.7));
        assert_eq!(snap.sanitized_native_fps(), Some(59.8));
        assert_eq!(snap.sanitized_framegen_fps(), Some(119.6));
        assert_eq!(snap.sanitized_frametime_ms(), Some(16.7));
        assert_eq!(snap.frametime_history.len(), 1);
        assert_eq!(snap.cpu_temp_c, Some(64.5));
        assert_eq!(snap.gpu_temp_c, Some(61.2));
        assert_eq!(snap.battery_percent, Some(82.0));
        assert_eq!(snap.pack.terminal_watts, Some(12.4));
        assert_eq!(snap.pack.temp_tenths_c, Some(350));
        assert_eq!(snap.battery_eta_mins, Some(90));
        assert!(snap.scanout_mode.as_deref().is_some_and(|s| s.contains("120/120")));

        // NaN/Inf inputs never panic and never substitute framegen for native FPS.
        let bad_snap = build_perf_hud_snapshot(&telemetry, Some(f32::NAN), Some(120.0), Some(f32::INFINITY));
        assert_eq!(bad_snap.sanitized_native_fps(), None);
        assert_eq!(bad_snap.sanitized_framegen_fps(), Some(120.0));
        assert!(bad_snap.frametime_history.is_empty());

        for level in PerfOverlayLevel::ALL {
            let line = format_frame_pacing_summary(Some(level), &telemetry);
            assert!(line.contains("12.4\u{00a0}W"), "level={level:?}, line={line}");
            assert!(line.contains(t!("Direct scanout")), "level={level:?}, line={line}");
        }
    }

    #[test]
    fn battery_eta_note_formats_charging_discharging_and_suppresses_on_fault() {
        let charging = BatteryTelemetry {
            percent: Some(50),
            state: ChargeState::Charging,
            power_mw: Some(15_000),
            ac_input_mw: None,
            remaining_secs: Some(2700),
            temp_tenths_c: None,
            fault: false,
            ..Default::default()
        };
        assert_eq!(
            format_battery_eta_note(&charging),
            Some(t!("Estimated charging time: {eta}", eta = "45m"))
        );

        let discharging = BatteryTelemetry {
            state: ChargeState::Discharging,
            remaining_secs: Some(5400),
            ..charging
        };
        assert_eq!(
            format_battery_eta_note(&discharging),
            Some(t!("Estimated battery remaining: {eta}", eta = "1h 30m"))
        );

        let faulted = BatteryTelemetry { fault: true, ..charging };
        assert_eq!(format_battery_eta_note(&faulted), None);

        let full = BatteryTelemetry { state: ChargeState::Full, ..charging };
        assert_eq!(format_battery_eta_note(&full), None);
    }

    #[test]
    fn w52_native_battery_detail_keeps_eta_low_and_external_meter_separate() {
        let charging = BatteryTelemetry {
            percent: Some(46), state: ChargeState::Charging, remaining_secs: Some(2700),
            ac: Some(true), ac_input_mw: Some(4853), power_mw: Some(1300),
            temp_tenths_c: Some(320), ..Default::default()
        };
        let detail = format_battery_summary_for(&charging, true);
        assert!(detail.contains(t!("Charging")) && detail.contains("45m"));
        assert!(detail.contains("↑1.3") && detail.contains(&format!("{}: 4.9", t!("AC"))));
        let draining = BatteryTelemetry {
            state: ChargeState::Discharging, ac: Some(false), low: true, ..charging
        };
        let detail = format_battery_summary_for(&draining, true);
        assert!(detail.contains(t!("Low battery")) && detail.contains("↓1.3"));
        assert!(!detail.contains(&format!("{}: 4.9", t!("AC"))));
        assert!(detail.contains(&t!("{time} left", time = "45m")));
        assert!(!detail.contains(&t!("{time} to full", time = "45m")));
        let unknown = BatteryTelemetry {
            percent: None, state: ChargeState::Unknown, remaining_secs: Some(2700),
            ..Default::default()
        };
        assert_eq!(format_battery_summary_for(&unknown, true), t!("Unavailable"));
        let external_only = BatteryTelemetry { ac: Some(true), ..Default::default() };
        assert_eq!(format_battery_summary_for(&external_only, true), t!("AC"));
        let full = BatteryTelemetry {
            percent: Some(100), state: ChargeState::Full, power_mw: None, ..charging
        };
        let detail = format_battery_summary_for(&full, true);
        assert!(detail.contains(&super::super::super::steam_ui::qam::performance::battery_full_label()));
        assert!(detail.contains(&format!("{}: 4.9", t!("AC"))));
        assert_eq!(detail.matches("4.9").count(), 1);
        assert!(format_battery_eta_note(&full).is_none());
    }

    #[test]
    fn drm_scanout_json_classifies_hardware_scaled_rotated_primary_as_hardware_direct() {
        for (rot, bw, bh) in [(8u64, 1280u32, 720u32), (2, 1280, 720), (8, 1600, 900)] {
            let line = format!(
                r#"{{"plane":42,"type":"primary","crtc":118,"fb":205,"stable":true,"rotation_mask":{rot},"destination":[1080,1920],"panel_crtc":118,"buffer":[{bw},{bh}]}}"#
            );
            assert_eq!(
                parse_drm_scanout_json(line.as_bytes()),
                DirectScanoutStatus::HardwareDirect {
                    rotation_mask: rot,
                    buffer: [bw, bh],
                    destination: [1080, 1920],
                },
                "rot={rot} buf={bw}x{bh}"
            );
        }

        // Height > 1088 exceeds SM8750 msm_dpu inline-rotation limit -> Unconfirmed.
        let too_tall = br#"{"plane":42,"type":"primary","crtc":118,"fb":206,"stable":true,"rotation_mask":8,"destination":[1080,1920],"panel_crtc":118,"buffer":[1920,1200]}"#;
        assert_eq!(parse_drm_scanout_json(too_tall), DirectScanoutStatus::Unconfirmed);
    }
}

#[cfg(test)]
mod w21_scope_tests {
    use super::*;
    #[test]
    fn same_app_relaunch_and_exit_discard_ready_telemetry() {
        let mut panel = Panel::default();
        panel.observe_playing(Some(42), 3);
        panel.snapshot = Some(TelemetrySnapshot::default());
        panel.observe_playing(Some(42), 3);
        assert!(panel.snapshot.is_some());
        panel.observe_playing(Some(42), 5);
        assert!(panel.snapshot.is_none());
        panel.snapshot = Some(TelemetrySnapshot::default());
        panel.observe_playing(None, 6);
        assert!(panel.snapshot.is_none());
    }
}

#[cfg(test)]
mod w22_profile_projection {
    use super::{ProfileReadback, ProfileSource as S, ReadbackTier as T};
    use client::armada_session::ArmadaPerfState as A;

    fn global(tier: &str) -> A {
        A { global: Some(Box::new(A { power_profile: Some(tier.into()), ..A::default() })), ..A::default() }
    }
    fn active(id: &str, tier: &str) -> A {
        A { override_state: Some(Box::new(A { appid: Some(id.into()), pid: Some(101),
            power_profile: Some(tier.into()), ..A::default() })), ..global("balanced") }
    }
    #[test]
    fn exact_before_override_after_is_the_only_restored_sequence() {
        let mut history = ProfileReadback::default();
        assert_eq!(history.observe(None, &global("balanced")), Some((S::Global, T::Balanced)));
        assert_eq!(history.observe(Some(7), &active("7","performance")), Some((S::Override,T::Performance)));
        assert_eq!(history.observe(None, &global("balanced")), Some((S::Restored,T::Balanced)));
        assert_eq!(history.observe(None, &global("balanced")), Some((S::Restored,T::Balanced)));
        assert_eq!(history.observe(None, &global("eco")), Some((S::Global,T::Eco)));
    }
    #[test]
    fn changed_baseline_same_tier_or_missing_before_never_prove_restore() {
        for (before, setting, after) in [(true,"performance","eco"), (true,"balanced","balanced"), (false,"eco","balanced")] {
            let mut h = ProfileReadback::default();
            if before { h.observe(None, &global("balanced")); }
            h.observe(Some(7), &active("7",setting));
            assert_eq!(h.observe(None, &global(after)).unwrap().0, S::Global);
        }
    }
    #[test]
    fn stamped_game_exit_cannot_replay_a_baseline_or_another_game() {
        use std::time::{Duration, Instant, SystemTime};
        use super::{ProfileReturn, STATUS_MAX_AGE};

        let tick = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let now = Instant::now();
        let mut panel = super::Panel::default();
        panel.observe_readback_owner(Some((9, 21)));
        panel.observe_playing_at(None, 30, now, tick(1));
        let baseline = (tick(1), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&baseline), tick(1), now, tick(2)),
            Some((S::Global, T::Balanced)));
        panel.observe_playing_at(Some(7), 31, now, tick(3));
        assert_eq!(panel.profile_history.accept(Some(7), Some(&baseline), tick(3), now, tick(3)), None);
        let game_a = (tick(4), active("7", "performance"));
        assert_eq!(panel.profile_history.accept(Some(7), Some(&game_a), tick(3), now, tick(4)),
            Some((S::Override, T::Performance)));
        panel.observe_playing_at(None, 32, now, tick(5));
        assert_eq!(panel.profile_history.accept(None, Some(&baseline), tick(5), now, tick(5)), None);
        let game_b = (tick(6), active("8", "eco"));
        assert_eq!(panel.profile_history.accept(None, Some(&game_b), tick(5), now, tick(6)), None);
        let rolled_back = (tick(5), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&rolled_back), tick(5), now, tick(6)), None);
        let phase = panel.profile_history.returning.unwrap();
        assert!(matches!(phase.at(now), ProfileReturn::Waiting { .. }));
        assert!(matches!(phase.at(now + STATUS_MAX_AGE), ProfileReturn::Unconfirmed { .. }));
        let changed = (tick(7), global("eco"));
        assert_eq!(panel.profile_history.accept(None, Some(&changed), tick(5), now, tick(7)), None);
        assert!(matches!(panel.profile_history.returning, Some(ProfileReturn::Unconfirmed { .. })));
        let older_matching = (tick(6), global("balanced"));
        let same_stamp_matching = (tick(7), global("balanced"));
        for sample in [&older_matching, &same_stamp_matching] {
            assert_eq!(panel.profile_history.accept(None, Some(sample), tick(5), now, tick(7)), None);
        }

        let restored = (tick(8), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&restored), tick(5), now, tick(8)),
            Some((S::Restored, T::Balanced)));
        assert!(panel.profile_history.returning.is_none());
        assert_eq!(panel.profile_history.accept(None, Some(&baseline), tick(5), now, tick(9)), None);
    }

    #[test]
    fn game_switch_and_owner_loss_retire_scope_and_restore_intent() {
        use std::time::{Duration, Instant, SystemTime};

        let tick = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let now = Instant::now();
        let mut panel = super::Panel::default();
        panel.observe_readback_owner(Some((9, 21)));
        panel.observe_playing_at(None, 30, now, tick(1));
        let baseline = (tick(1), global("balanced"));
        panel.profile_history.accept(None, Some(&baseline), tick(1), now, tick(2));
        panel.observe_playing_at(Some(7), 31, now, tick(3));
        let game_a = (tick(4), active("7", "performance"));
        panel.profile_history.accept(Some(7), Some(&game_a), tick(3), now, tick(4));

        panel.observe_playing_at(Some(8), 32, now, tick(5));
        assert_eq!(panel.profile_history.accept(Some(8), Some(&game_a), tick(5), now, tick(5)), None);
        assert_eq!(panel.profile_history.accept(Some(8), Some(&baseline), tick(5), now, tick(5)), None);
        let game_b = (tick(6), active("8", "eco"));
        assert_eq!(panel.profile_history.accept(Some(8), Some(&game_b), tick(5), now, tick(6)),
            Some((S::Override, T::Eco)));
        panel.observe_playing_at(None, 33, now, tick(7));
        assert!(panel.profile_history.returning.is_none());
        let new_global = (tick(8), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&new_global), tick(7), now, tick(8)),
            Some((S::Global, T::Balanced)));
        panel.observe_playing_at(Some(7), 34, now, tick(9));
        let game_a2 = (tick(10), active("7", "performance"));
        panel.profile_history.accept(Some(7), Some(&game_a2), tick(9), now, tick(10));
        panel.observe_playing_at(None, 35, now, tick(11));
        assert!(panel.profile_history.returning.is_some());
        // The production readback owner becomes None while reconnecting.
        panel.observe_readback_owner(None);
        assert!(panel.profile_history.returning.is_none() && panel.profile_readout.is_none());
        panel.observe_readback_owner(Some((9, 22)));
        assert!(panel.profile_history.baseline.is_none());
    }

    #[test]
    fn launcher_interlude_and_same_account_reconnect_never_promote_delayed_a_to_b() {
        use std::time::{Duration, Instant, SystemTime};
        let tick = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let now = Instant::now();
        let mut panel = super::Panel::default();
        panel.observe_readback_owner(Some((9, 21)));
        panel.observe_playing_at(None, 30, now, tick(1));
        let baseline = (tick(1), global("balanced"));
        panel.profile_history.accept(None, Some(&baseline), tick(1), now, tick(2));
        panel.observe_playing_at(Some(7), 31, now, tick(3));
        let game_a = (tick(4), active("7", "performance"));
        panel.profile_history.accept(Some(7), Some(&game_a), tick(3), now, tick(4));
        panel.observe_playing_at(None, 32, now, tick(5));
        assert!(panel.profile_history.returning.is_some());

        panel.observe_playing_at(Some(8), 33, now, tick(6));
        assert!(panel.profile_history.returning.is_none() && panel.profile_history.baseline.is_none());
        let delayed_a = (tick(7), active("7", "performance"));
        let unowned = (tick(8), global("balanced"));
        for sample in [Some(&delayed_a), Some(&unowned), None] {
            assert_eq!(panel.profile_history.accept(Some(8), sample, tick(6), now, tick(8)), None);
        }

        panel.observe_readback_owner(None);
        panel.observe_readback_owner(Some((9, 22)));
        panel.observe_playing_at(Some(8), 33, now, tick(9));
        let delayed_a = (tick(10), active("7", "performance"));
        let unowned = (tick(11), global("balanced"));
        for sample in [Some(&delayed_a), Some(&unowned), None] {
            assert_eq!(panel.profile_history.accept(Some(8), sample, tick(9), now, tick(11)), None);
        }
        panel.observe_playing_at(None, 34, now, tick(12));
        assert!(panel.profile_history.returning.is_none());
        assert_eq!(panel.profile_history.accept(None, Some(&unowned), tick(12), now, tick(12)),
            Some((S::Global, T::Balanced)));
    }

    #[test]
    fn other_app_inactive_missing_pid_and_bad_tier_are_unknown() {
        let mut h = ProfileReadback::default();
        let mut a = active("7","eco");
        assert_eq!(h.observe(Some(8), &a), None);
        a.override_state.as_mut().unwrap().active = Some(false);
        assert_eq!(h.observe(Some(7), &a), None);
        a.override_state.as_mut().unwrap().active = None;
        a.override_state.as_mut().unwrap().pid = None;
        assert_eq!(h.observe(Some(7), &a), None);
        assert_eq!(h.observe(None, &global("non-preset text")), None);
        assert_eq!(h.observe(None, &A::default()), None);
    }

    #[test]
    fn m28c_in_game_per_game_global_return_fences_stale_override_and_accepts_fresh_return() {
        use std::time::{Duration, Instant, SystemTime};
        use client::perf_profile::{FpsLimit, LaunchFrameLimitSource as Src, NativePerfPhase as Phase};

        let tick = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let now = Instant::now();
        let mut panel = super::Panel::default();
        panel.observe_readback_owner(Some((9, 21)));
        panel.observe_playing_at(None, 30, now, tick(1));

        let baseline = (tick(1), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&baseline), tick(1), now, tick(2)),
            Some((S::Global, T::Balanced)));

        // Game A launches with a Performance per-game override.
        panel.observe_playing_at(Some(7), 31, now, tick(3));
        let override_perf = (tick(4), active("7", "performance"));
        assert_eq!(panel.profile_history.accept(Some(7), Some(&override_perf), tick(3), now, tick(4)),
            Some((S::Override, T::Performance)));

        // User disables per-game profile in-game (returns to Global): daemon writes global at t=5.
        let withdrawn_global = (tick(5), global("balanced"));
        assert_eq!(panel.profile_history.accept(Some(7), Some(&withdrawn_global), tick(3), now, tick(5)), None);

        // A stale/replayed pre-withdrawal override sample at t=4 must NOT resurrect Performance.
        assert_eq!(panel.profile_history.accept(Some(7), Some(&override_perf), tick(3), now, tick(6)), None);

        // User re-enables per-game profile in-game with Eco: only a strictly newer write at t=6 confirms it.
        let override_eco = (tick(6), active("7", "eco"));
        assert_eq!(panel.profile_history.accept(Some(7), Some(&override_eco), tick(3), now, tick(6)),
            Some((S::Override, T::Eco)));

        // Exiting Game A requires a post-t=6 matching baseline write to confirm restoration.
        panel.observe_playing_at(None, 32, now, tick(7));
        assert_eq!(panel.profile_history.accept(None, Some(&withdrawn_global), tick(7), now, tick(7)), None);
        assert_eq!(panel.profile_history.accept(None, Some(&override_eco), tick(7), now, tick(7)), None);
        let restored = (tick(8), global("balanced"));
        assert_eq!(panel.profile_history.accept(None, Some(&restored), tick(7), now, tick(8)),
            Some((S::Restored, T::Balanced)));

        // Frame-limit readback caption stays faithful to launch authority vs current selection.
        let matched = super::frame_limit_caption(FpsLimit::Fps60, Some(Src::AuroraStaticRequest { fps: 60 }), Phase::Unavailable);
        assert!(matched.contains("60 FPS"));
        let mismatch = super::frame_limit_caption(FpsLimit::Fps40, Some(Src::AuroraStaticRequest { fps: 60 }), Phase::Unavailable);
        assert!(mismatch.contains("60 FPS") && mismatch != matched);
        let off_released = super::frame_limit_caption(FpsLimit::Off, Some(Src::NoKnownProcessRequest), Phase::Restored);
        assert!(off_released.contains(i18n::t!("In-game frame pacing released")));
        let paused_pending = super::frame_limit_caption(FpsLimit::Fps60, Some(Src::NoKnownProcessRequest), Phase::Pending);
        assert!(paused_pending.contains(i18n::t!("Waiting for a runtime receipt")));
        let external = super::frame_limit_caption(FpsLimit::Fps60, Some(Src::ExternalRequest), Phase::Unavailable);
        assert!(external.contains(i18n::t!("Managed by another renderer or launch option")));
    }
}

#[cfg(test)]
#[test]
fn m47f_thermal_readback_rejects_missing_future_and_expired_gpu_sample() {
    let now = Instant::now();
    let step = Duration::from_millis(1);
    let hot = ThermalTelemetry { cpu_tenths_c: Some(837), gpu_tenths_c: Some(768) };
    let mut panel = Panel::default();
    for stamp in [None, Some(now + step), Some(now.checked_sub(STATUS_MAX_AGE).unwrap())] {
        panel.snapshot = Some(TelemetrySnapshot {
            thermals: hot, thermal_observed_at: stamp, ..Default::default()
        });
        let observed = panel.thermal_readback_at(now);
        assert!(observed.is_none(), "bad source clock must not publish CPU/GPU values: {stamp:?}");
        assert_eq!(
            format_thermals_summary(&observed.map(|(values, _)| values).unwrap_or_default()),
            t!("Unavailable")
        );
    }
    let gpu = ThermalTelemetry { cpu_tenths_c: None, gpu_tenths_c: Some(514) };
    panel.snapshot = Some(TelemetrySnapshot {
        thermals: gpu, thermal_observed_at: Some(now), ..Default::default()
    });
    let (observed, remaining) = panel.thermal_readback_at(now + STATUS_MAX_AGE - step).unwrap();
    assert_eq!((observed, remaining), (gpu, step));
    assert_eq!(format_thermals_summary(&observed), format!("CPU — · GPU {}", format_temp_tenths(514)));
    assert!(panel.thermal_readback_at(now + STATUS_MAX_AGE).is_none());
    panel.snapshot = Some(TelemetrySnapshot {
        thermal_observed_at: Some(now), ..Default::default()
    });
    assert!(panel.thermal_readback_at(now).is_none(), "a successful poll with no sensors is not a sample");
}

#[cfg(test)]
#[test]
fn m47f_frame_limit_caption_distinguishes_launch_requests_from_valid_runtime_receipts() {
    use client::perf_profile::{FpsLimit as F, LaunchFrameLimitSource as S, NativePerfPhase as P};

    let no_process = Some(S::NoKnownProcessRequest);
    let applied = P::Applied { sequence: 81 };
    let unavailable = format!("{} · {}", t!("FPS limit"), t!("Readback unavailable"));
    for (selection, source, phase) in [
        (F::Fps40, None, applied),
        (F::Fps40, no_process, P::Applied { sequence: 0 }),
        (F::Off, no_process, applied),
        (F::Fps40, no_process, P::Restored),
        (F::Fps40, no_process, P::Partial { sequence: 81 }),
        (F::Fps40, no_process, P::Unavailable),
        (F::Fps40, Some(S::AuroraStaticRequest { fps: 0 }), applied),
    ] {
        assert_eq!(frame_limit_caption(selection, source, phase), unavailable, "{selection:?}, {source:?}, {phase:?}");
    }
    assert_eq!(frame_limit_caption(F::Fps40, no_process, applied),
        format!("{} · {}", t!("FPS limit"), t!("Applied to this game")));
    assert_eq!(frame_limit_caption(F::Off, no_process, P::Restored),
        format!("{} · {}", t!("FPS limit"), t!("In-game frame pacing released")));
    assert_eq!(frame_limit_caption(F::Fps40, Some(S::ExternalRequest), applied),
        format!("{} · {}", t!("FPS limit"), t!("Managed by another renderer or launch option")));
    let launch = Some(S::AuroraStaticRequest { fps: 60 });
    let launch_label = t!("Frame limit requested at launch: {fps} FPS", fps = 60);
    assert_eq!(frame_limit_caption(F::Fps60, launch, P::Unavailable), launch_label);
    assert_eq!(frame_limit_caption(F::Fps40, launch, applied),
        format!("{launch_label} · {}", t!("Restart the game to change the launch frame limit")));
}

#[cfg(test)]
#[test]
fn m47f_applied_profile_does_not_revive_older_receipt_after_newer_wrong_game_sample() {
    use std::time::SystemTime;
    use client::armada_session::parse_perf_state_str;

    let tick = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let sample = |stamp, app: u32, tier: &str| {
        let raw = format!(r#"{{"active":true,"override":{{"appid":{app},"pid":101,"active":true,"powerProfile":"{tier}"}},"global":{{"powerProfile":"Balanced"}}}}"#);
        (tick(stamp), parse_perf_state_str(&raw).unwrap())
    };
    let now = Instant::now();
    let mut history = ProfileReadback::default();
    let game = Some(7);
    let start = tick(3);
    let a = sample(4, 7, "Performance");
    assert_eq!(history.accept(game, Some(&a), start, now, tick(4)),
        Some((ProfileSource::Override, ReadbackTier::Performance)));
    let other = sample(6, 8, "Balanced");
    assert_eq!(history.accept(game, Some(&other), start, now, tick(6)), None);
    for old in [a, sample(5, 7, "Eco"), sample(6, 7, "Eco")] {
        assert_eq!(history.accept(game, Some(&old), start, now, tick(6)), None,
            "an older or same-stamped replacement is not current after a newer inconclusive readback");
    }
    let fresh = sample(7, 7, "Eco");
    assert_eq!(history.accept(game, Some(&fresh), start, now, tick(7)),
        Some((ProfileSource::Override, ReadbackTier::Eco)));
}
