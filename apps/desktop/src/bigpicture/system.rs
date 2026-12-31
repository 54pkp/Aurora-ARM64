//! Cached host system status and serialized non-blocking controls for Big Picture /
//! Steam Deck Game Mode: local clock, battery, Linux audio volume/mute, backlight
//! brightness, and session info. All device writes are serialized and coalesced on a
//! single background worker so rapid controller steps never land out of order.

use std::sync::atomic::AtomicBool;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod controls;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod telemetry;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use controls::{Backlight, Output, RadioState, SystemMonitor};
// Radio outcomes are pure data: portable QAM tests do not need the device worker.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod radio_error;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub use radio_error::RadioError;
// QAM reads the existing snapshot type; keep the controls implementation
// private instead of exposing all of its device-control entry points.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use controls::Controls;
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub use controls::Target;

/// System power (lock, sleep, restart, shut down) through logind. Portable
/// capability/confirmation logic; the live bus is compiled on Linux only.
pub(crate) mod power;
pub(crate) use power::PowerMonitor;
/// P06c.04: Strict system-process protection guard for task termination and cleanup.
pub(crate) mod process_guard;

pub(crate) mod display_ergonomics;
pub(crate) mod net_diag;
pub(crate) mod dock_profile;
pub(crate) mod audio_mixer;
pub(crate) mod hardware_info;
pub(crate) mod family_pin;
pub(crate) mod notif_rules;
pub(crate) mod accessibility;
pub(crate) mod armada_power;
pub(crate) mod bluez_manager;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod clock;
pub(crate) mod clock_recovery;
pub(crate) mod panel_refresh;
pub(crate) mod recording;
pub(crate) mod recording_audio;

impl SystemStatus {
    pub(crate) fn battery_display(&self, bolt: &str) -> Option<String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.battery_badge(bolt) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { self.battery_percent.map(|p| if self.battery_charging { format!("{bolt} {p}%") } else { format!("{p}%") }) }
    }

    /// Availability and an in-flight Wi-Fi write invalidate the published
    /// association. General control loading can also be an audio-only read.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn wifi_snapshot_unsettled(&self) -> bool {
        self.controls.unavailable || self.controls.wifi_read_pending()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn visible_wifi_link(&self) -> telemetry::Wifi {
        net_diag::default_network_details::published_link(
            self.health.wifi,
            self.wifi_snapshot_unsettled(),
            self.health.wifi_details.rfkill_blocked || self.health.wifi_details.airplane_mode,
        )
    }

    /// Read-only header association evidence, independent of signal strength.
    /// The existing visible sample already clears stale/pending writes.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn header_wifi_association(&self) -> (Option<bool>, bool) {
        match self.visible_wifi_link() {
            telemetry::Wifi::Connected => (Some(true), false),
            telemetry::Wifi::Disconnected | telemetry::Wifi::Blocked | telemetry::Wifi::Unavailable => (Some(false), false),
            telemetry::Wifi::Connecting => (None, true),
            telemetry::Wifi::Unknown => (None, false),
        }
    }

    /// Distinguish affirmative link-down evidence from a pending/missing sample.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn wifi_known_disconnected(&self) -> bool {
        matches!(
            self.visible_wifi_link(),
            telemetry::Wifi::Disconnected | telemetry::Wifi::Blocked | telemetry::Wifi::Unavailable
        )
    }

    pub(crate) fn bluetooth_active(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            matches!(self.effective_bluetooth_power(), telemetry::BluetoothPower::On)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            false
        }
    }
}

static RUNTIME_TOUCHSCREEN: AtomicBool = AtomicBool::new(false);

/// Positive provenance for touchscreen capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchscreenSource {
    /// Direct touchscreen capabilities verified in Linux `/sys/class/input`.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    SysfsInput,
    /// Real touch input event (`Event::Touch`) observed at runtime.
    RuntimeTouch,
    /// Explicit `AURORA_TOUCHSCREEN` environment override.
    EnvOverride,
    /// Steam Deck hardware/session profile fallback (no direct input node confirmed).
    SteamDeckProfile,
}

/// Provenance for confirmed absence of a direct touchscreen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchscreenAbsentSource {
    /// All enumerated `/sys/class/input/inputN` devices were readable and none exposed direct touch.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    SysfsInput,
    /// Explicitly disabled via `AURORA_TOUCHSCREEN=0`.
    EnvOverride,
}

/// Reason touchscreen capability could neither be confirmed present nor confirmed absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchscreenUnavailableReason {
    /// Platform or session exposes no sysfs input inventory provider.
    NoProvider,
    /// Permission denied reading `/sys/class/input` or device capability files.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    PermissionDenied,
    /// `/sys/class/input` enumerated zero `inputN` devices.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    EmptyInventory,
    /// Input directory or required capability files were missing, unreadable, or malformed.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    UnreadableCapabilities,
    /// Hardware probe is disabled or unavailable (e.g. demo/isolated probe or worker unavailable).
    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    ProbeDisabled,
}

/// Read-only touchscreen capability readback with explicit provenance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchscreenReadback {
    /// Deferred background hardware probe has not completed yet.
    #[default]
    Pending,
    /// Touchscreen detected (or explicitly enabled / Deck profile fallback) with provenance.
    Detected(TouchscreenSource),
    /// Confirmed no direct touchscreen is present.
    ConfirmedAbsent(TouchscreenAbsentSource),
    /// Presence could not be determined; never collapsed to confirmed absent.
    Unavailable(TouchscreenUnavailableReason),
}

impl TouchscreenReadback {
    /// Boolean compatibility accessor for runtime/login consumers.
    pub const fn is_detected(self) -> bool {
        matches!(self, Self::Detected(_))
    }

    /// True only for direct positive evidence (sysfs input, observed touch, or explicit override),
    /// distinct from a Steam Deck profile fallback.
    #[cfg(test)]
    pub const fn has_positive_evidence(self) -> bool {
        matches!(
            self,
            Self::Detected(
                TouchscreenSource::SysfsInput
                    | TouchscreenSource::RuntimeTouch
                    | TouchscreenSource::EnvOverride
            )
        )
    }

    #[cfg(test)]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    #[cfg(test)]
    pub const fn is_confirmed_absent(self) -> bool {
        matches!(self, Self::ConfirmedAbsent(_))
    }

    #[cfg(test)]
    pub const fn is_unavailable(self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

/// Combine deferred hardware discovery, probe availability, and runtime touch
/// observation into a read-only [`TouchscreenReadback`]. Observed touch input
/// always latches positive evidence even while discovery is pending or denied.
pub(crate) fn resolve_touchscreen_readback(
    probe: Option<TouchscreenReadback>,
    runtime_touch_observed: bool,
    probe_disabled: bool,
) -> TouchscreenReadback {
    if runtime_touch_observed {
        return TouchscreenReadback::Detected(TouchscreenSource::RuntimeTouch);
    }
    match probe {
        Some(readback) => readback,
        None if probe_disabled => {
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::ProbeDisabled)
        }
        None => TouchscreenReadback::Pending,
    }
}

/// Provenance of the startup host display PPI estimate (cached once, not live per-output).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub enum StaticDisplayPpiSource {
    /// Process environment override `AURORA_DISPLAY_PPI`.
    EnvOverride,
    /// Startup Linux DRM sysfs EDID from an internal panel (`eDP`/`DSI`).
    InitialInternalEdid { connector: String },
    /// Startup Linux DRM sysfs EDID from an external connector.
    InitialExternalEdid { connector: String },
    /// Static Steam Deck panel estimate (210 PPI) when no EDID was read.
    SteamDeckEstimate,
}

/// Read-only provenance for startup/static host display PPI discovery.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum StaticDisplayPpiReadback {
    /// Deferred background hardware probe has not completed yet.
    #[default]
    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    Pending,
    /// A static startup PPI value was read, along with its non-live provenance.
    Available {
        ppi: f32,
        #[allow(dead_code)]
        source: StaticDisplayPpiSource,
    },
    /// No valid startup PPI could be read.
    Unavailable,
}

impl StaticDisplayPpiReadback {
    pub fn ppi(&self) -> Option<f32> {
        match self {
            Self::Available { ppi, .. } if ppi.is_finite() && (45.0..=500.0).contains(ppi) => {
                Some(*ppi)
            }
            _ => None,
        }
    }
}

/// Physical output rotation from a live read-only compositor output provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum OutputRotation {
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl OutputRotation {
    pub const fn oriented_size(self, width_px: u32, height_px: u32) -> (u32, u32) {
        match self {
            Self::Normal | Self::Rotate180 => (width_px, height_px),
            Self::Rotate90 | Self::Rotate270 => (height_px, width_px),
        }
    }
}

/// Exact identity, generation, mode, and rotation of one unique active output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedOutputIdentity {
    /// Non-zero monotonic output generation from the live provider.
    pub generation: u64,
    /// Connector name (e.g. `DSI-1`, `DP-1`, `HDMI-A-1`).
    pub connector: String,
    /// Optional compositor output node / display instance discriminator so a
    /// replug on the same connector name cannot inherit old density.
    pub output_node: Option<u64>,
    /// Active physical mode in native KMS pixels.
    pub mode_px: (u32, u32),
    /// Verified output rotation from the same observation.
    pub rotation: OutputRotation,
}

impl VerifiedOutputIdentity {
    pub fn is_valid(&self) -> bool {
        self.generation != 0
            && !self.connector.trim().is_empty()
            && self.mode_px.0 >= 320
            && self.mode_px.1 >= 240
    }

    pub const fn oriented_mode_px(&self) -> (u32, u32) {
        self.rotation.oriented_size(self.mode_px.0, self.mode_px.1)
    }
}

/// Verified physical pixel density bound to one exact current output identity/generation.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedOutputDensity {
    pub output: VerifiedOutputIdentity,
    /// Physical PPI derived from this exact output's verified EDID/panel proof.
    pub ppi: f32,
}

impl VerifiedOutputDensity {
    pub fn is_valid(&self) -> bool {
        self.output.is_valid() && self.ppi.is_finite() && (45.0..=500.0).contains(&self.ppi)
    }
}

// This is the static part of two observations from the authenticated Sway
// worker. Keep the full transform for the join, even when a flip shares
// the same orientation and visible size. A connector label alone is not proof.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DensityOutputTarget {
    pub(crate) connector: String,
    node: u64,
    mode: (u32, u32, u32),
    transform: &'static str,
    rotation: OutputRotation,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn drm_connector_number(name: &str) -> Option<(u32, u32)> {
    let (kind, suffix) = name.rsplit_once('-')?;
    let kind = match kind {
        "VGA" => 1,
        "DVI-I" => 2,
        "DVI-D" => 3,
        "DVI-A" => 4,
        "DP" => 10,
        "HDMI-A" => 11,
        "HDMI-B" => 12,
        "eDP" => 14,
        "DSI" => 16,
        _ => return None,
    };
    if suffix.is_empty() || suffix.len() > 9 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((kind, suffix.parse::<u32>().ok().filter(|&id| id > 0)?))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DensityOutputTarget {
    pub(crate) fn from_outputs(
        outputs: &serde_json::Value,
    ) -> Result<Self, OutputDensityUnavailableReason> {
        use OutputDensityUnavailableReason::{AmbiguousTopology, IdentityOrViewportMismatch};
        let rows = outputs.as_array().ok_or(AmbiguousTopology)?;
        let mut active = rows.iter().filter(|row| row["active"] != false);
        let row = active.next().ok_or(AmbiguousTopology)?;
        if active.next().is_some() || row["active"] != true || row["power"] != true {
            return Err(AmbiguousTopology);
        }
        let name = row["name"].as_str().ok_or(IdentityOrViewportMismatch)?;
        if row["non_desktop"] == true || drm_connector_number(name).is_none() {
            return Err(AmbiguousTopology);
        }
        let node = row["id"].as_u64().filter(|&id| id != 0).ok_or(IdentityOrViewportMismatch)?;
        if rows.iter().filter(|r| r["name"].as_str() == Some(name) || r["id"].as_u64() == Some(node)).count() != 1 {
            return Err(AmbiguousTopology);
        }
        let mode = &row["current_mode"];
        let field = |key: &str, min: u32, max: u32| {
            mode[key].as_u64().and_then(|v| u32::try_from(v).ok())
                .filter(|v| (min..=max).contains(v)).ok_or(IdentityOrViewportMismatch)
        };
        let mode = (field("width", 320, 16_384)?, field("height", 240, 16_384)?, field("refresh", 1, 1_000_000)?);
        let (transform, rotation) = match row["transform"].as_str() {
            Some("normal") => ("normal", OutputRotation::Normal),
            Some("90") => ("90", OutputRotation::Rotate90),
            Some("180") => ("180", OutputRotation::Rotate180),
            Some("270") => ("270", OutputRotation::Rotate270),
            Some("flipped") => ("flipped", OutputRotation::Normal),
            Some("flipped-90") => ("flipped-90", OutputRotation::Rotate90),
            Some("flipped-180") => ("flipped-180", OutputRotation::Rotate180),
            Some("flipped-270") => ("flipped-270", OutputRotation::Rotate270),
            _ => return Err(IdentityOrViewportMismatch),
        };
        Ok(Self { connector: name.to_owned(), node, mode, transform, rotation })
    }

    pub(crate) fn readback(
        &self,
        current: &Self,
        sampled: Option<DrmDensityRead>,
        generation: u64,
    ) -> CurrentOutputDensityReadback {
        use CurrentOutputDensityReadback::{Unavailable, Verified};
        use OutputDensityUnavailableReason::{IdentityOrViewportMismatch, NoVerifiedEdid};
        if self != current || generation == 0 {
            return Unavailable(IdentityOrViewportMismatch);
        }
        let Some(drm) = sampled else { return Unavailable(NoVerifiedEdid); };
        // Kernel and wlroots derive refresh from the same dot clock; allow a
        // few milli-Hz of division/rounding, never a nominal integer rate.
        if (drm.mode.0, drm.mode.1) != (self.mode.0, self.mode.1)
            || drm.mode.2.abs_diff(self.mode.2) > 5
        {
            return Unavailable(IdentityOrViewportMismatch);
        }
        let (mm_w, mm_h) = drm.millimeters;
        if !(40..=4096).contains(&mm_w) || !(40..=4096).contains(&mm_h) {
            return Unavailable(NoVerifiedEdid);
        }
        let ppi_x = 25.4 * self.mode.0 as f32 / mm_w as f32;
        let ppi_y = 25.4 * self.mode.1 as f32 / mm_h as f32;
        if ![ppi_x, ppi_y].iter().all(|p| (45.0..=500.0).contains(p))
            || ppi_x.max(ppi_y) > 1.10 * ppi_x.min(ppi_y)
        {
            return Unavailable(NoVerifiedEdid);
        }
        Verified(VerifiedOutputDensity {
            output: VerifiedOutputIdentity {
                generation, connector: self.connector.clone(), output_node: Some(self.node),
                mode_px: (self.mode.0, self.mode.1), rotation: self.rotation,
            },
            ppi: (ppi_x + ppi_y) * 0.5,
        })
    }
}

/// Live cached DRM display_info on the exact active KMS connector. The
/// driver's panel dimensions (when provided) work without an EDID on DSI.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrmDensityRead {
    pub(crate) mode: (u32, u32, u32),
    pub(crate) millimeters: (u32, u32),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn read_current_drm_density(target: &DensityOutputTarget) -> Option<DrmDensityRead> {
    use std::{fs, os::fd::{AsRawFd, RawFd}, os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt}, path::Path};

    // Linux DRM UAPI; all three ioctls are read-only. GETCONNECTOR's mode
    // count is deliberately nonzero (drmModeGetConnectorCurrent semantics):
    // requesting zero modes could synchronously force-probe a connection.
    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct Mode {
        clock_khz: u32,
        hdisplay: u16, hsync_start: u16, hsync_end: u16, htotal: u16, hskew: u16,
        vdisplay: u16, vsync_start: u16, vsync_end: u16, vtotal: u16, vscan: u16,
        vrefresh: u32, flags: u32, kind: u32, name: [u8; 32],
    }
    #[repr(C)]
    #[derive(Default)]
    struct Connector {
        encoders_ptr: u64, modes_ptr: u64, props_ptr: u64, prop_values_ptr: u64,
        count_modes: u32, count_props: u32, count_encoders: u32, encoder_id: u32,
        id: u32, kind: u32, kind_id: u32, connection: u32,
        width_mm: u32, height_mm: u32, subpixel: u32, pad: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Encoder { id: u32, kind: u32, crtc: u32, possible_crtcs: u32, possible_clones: u32 }
    #[repr(C)]
    #[derive(Default)]
    struct Crtc {
        connectors_ptr: u64, connector_count: u32, id: u32, fb_id: u32,
        x: u32, y: u32, gamma_size: u32, mode_valid: u32, mode: Mode,
    }
    const _: () = {
        assert!(std::mem::size_of::<Mode>() == 68);
        assert!(std::mem::size_of::<Connector>() == 80);
        assert!(std::mem::size_of::<Encoder>() == 20);
        assert!(std::mem::size_of::<Crtc>() == 104);
    };
    fn get<T>(fd: RawFd, nr: u32, data: &mut T) -> Option<()> {
        let request = (3 << 30) | ((std::mem::size_of::<T>() as u32) << 16) | (u32::from(b'd') << 8) | nr;
        // SAFETY: each caller supplies the matching writable repr(C) DRM UAPI
        // struct for a live read-only DRM fd; its only nested pointer is below.
        (unsafe { libc::ioctl(fd, request as libc::Ioctl, std::ptr::from_mut(data)) } == 0).then_some(())
    }
    fn connector(fd: RawFd, id: u32) -> Option<Connector> {
        let mut mode = Mode::default();
        // The kernel is given space for at most this one mode.
        let mut out = Connector {
            id, count_modes: 1, modes_ptr: std::ptr::from_mut(&mut mode) as usize as u64,
            ..Default::default()
        };
        get(fd, 0xa7, &mut out)?;
        (out.id == id && out.connection == 1 && out.encoder_id != 0).then_some(out)
    }
    fn connected_connector(
        sys: &Path,
        name: &str,
    ) -> Option<(String, std::path::PathBuf, u32, (u64, u64))> {
        let mut found = None;
        for entry in fs::read_dir(sys).ok()? {
            let entry = entry.ok()?;
            let leaf = entry.file_name();
            let Some((card, suffix)) = leaf.to_str().and_then(|s| s.split_once('-')) else { continue; };
            let Some(slot) = card.strip_prefix("card") else { continue; };
            if slot.is_empty() || slot.len() > 8 || !slot.bytes().all(|b| b.is_ascii_digit()) || suffix != name {
                continue;
            }
            let path = entry.path();
            let status = read_small_text(&path.join("status"), 64)?;
            if status.trim() == "disconnected" { continue; }
            if status.trim() != "connected" || found.is_some() { return None; }
            let id = read_small_text(&path.join("connector_id"), 32)?.trim().parse::<u32>().ok()?;
            if id == 0 || read_small_text(&path.join("enabled"), 64)?.trim() != "enabled" {
                return None;
            }
            let meta = fs::metadata(&path).ok()?;
            found = Some((card.to_owned(), path, id, (meta.dev(), meta.ino())));
        }
        found
    }
    let sys = Path::new("/sys/class/drm");
    let endpoint = connected_connector(sys, &target.connector)?;
    let (card, _, id, _) = &endpoint;
    let dev = read_small_text(&sys.join(card).join("dev"), 32)?;
    let (major, minor) = dev.trim().split_once(':')?;
    let rdev = libc::makedev(major.parse().ok()?, minor.parse().ok()?);
    let drm_file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new("/dev/dri").join(card)).ok()?;
    let stat = drm_file.metadata().ok()?;
    if !stat.file_type().is_char_device() || stat.rdev() != rdev { return None; }
    let fd = drm_file.as_raw_fd();
    let first = connector(fd, *id)?;
    if drm_connector_number(&target.connector) != Some((first.kind, first.kind_id)) { return None; }
    let mut encoder = Encoder { id: first.encoder_id, ..Default::default() };
    get(fd, 0xa6, &mut encoder)?;
    if encoder.id != first.encoder_id || encoder.crtc == 0 { return None; }
    let mut crtc = Crtc { id: encoder.crtc, ..Default::default() };
    get(fd, 0xa1, &mut crtc)?;
    if crtc.id != encoder.crtc || crtc.mode_valid != 1 { return None; }
    let mode = crtc.mode;
    if mode.htotal < mode.hdisplay || mode.vtotal < mode.vdisplay { return None; }
    let mut clock = u64::from(mode.clock_khz) * 1_000_000;
    let mut ticks = u64::from(mode.htotal) * u64::from(mode.vtotal) * u64::from(mode.vscan.max(1));
    if mode.flags & (1 << 4) != 0 { clock *= 2; } // DRM_MODE_FLAG_INTERLACE
    if mode.flags & (1 << 5) != 0 { ticks *= 2; } // DRM_MODE_FLAG_DBLSCAN
    let hz = u32::try_from((clock + ticks / 2).checked_div(ticks)?).ok()?;
    // Recheck association and full timings; a reused connector/encoder ID
    // alone cannot make a concurrent CRTC switch look current.
    let mut after_encoder = Encoder { id: first.encoder_id, ..Default::default() };
    get(fd, 0xa6, &mut after_encoder)?;
    if (after_encoder.id, after_encoder.crtc) != (encoder.id, encoder.crtc) { return None; }
    let mut after_crtc = Crtc { id: after_encoder.crtc, ..Default::default() };
    get(fd, 0xa1, &mut after_crtc)?;
    if (after_crtc.id, after_crtc.mode_valid, after_crtc.mode) != (crtc.id, 1, mode) { return None; }
    let after = connector(fd, *id)?;
    if (after.kind, after.kind_id, after.encoder_id, after.width_mm, after.height_mm)
        != (first.kind, first.kind_id, first.encoder_id, first.width_mm, first.height_mm)
        || connected_connector(sys, &target.connector)? != endpoint
    {
        return None;
    }
    Some(DrmDensityRead {
        mode: (u32::from(mode.hdisplay), u32::from(mode.vdisplay), hz),
        millimeters: (first.width_mm, first.height_mm),
    })
}

/// Why no verified current-output physical density is available for Auto root scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum OutputDensityUnavailableReason {
    /// No live read-only current-output density provider exists on this host/session.
    MissingProvider,
    /// Live current-output provider has not settled an observation yet.
    Pending,
    /// Multiple active outputs or non-unique topology (ambiguous root output).
    AmbiguousTopology,
    /// Output identity, generation, rotation, or viewport geometry changed.
    IdentityOrViewportMismatch,
    /// The current output did not provide a verified EDID or panel physical size.
    NoVerifiedEdid,
}

/// Read-only live current-output density readback for Auto root scale.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub enum CurrentOutputDensityReadback {
    /// Verified current output identity, generation, rotation, and physical PPI.
    Verified(VerifiedOutputDensity),
    /// No current verified proof; Auto root scale uses existing neutral/default.
    Unavailable(OutputDensityUnavailableReason),
}

impl Default for CurrentOutputDensityReadback {
    fn default() -> Self {
        Self::Unavailable(OutputDensityUnavailableReason::MissingProvider)
    }
}

#[derive(Default)]
struct HostHardwareInfo {
    session_label: String,
    is_steam_deck: bool,
    touchscreen: TouchscreenReadback,
    display_ppi_readback: StaticDisplayPpiReadback,
}

static HARDWARE: OnceLock<HostHardwareInfo> = OnceLock::new();

fn host_hardware_info() -> &'static HostHardwareInfo {
    HARDWARE.get_or_init(|| {
        let is_steam_deck = detect_steam_deck();
        let touchscreen = detect_touchscreen_readback(is_steam_deck);
        let display_ppi_readback = detect_display_ppi_readback(is_steam_deck);
        let session_label = detect_session_label();
        HostHardwareInfo { session_label, is_steam_deck, touchscreen, display_ppi_readback }
    })
}

/// Read-only snapshot rendered by the top bar, Quick Access drawer, and System settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStatus {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) health: telemetry::Health,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub controls: controls::Controls,
    /// Local wall-clock time formatted as `HH:MM`.
    pub clock: String,
    /// Seconds until the next minute boundary (for idle repaint scheduling).
    pub secs_until_next_minute: u64,
    /// Battery charge 0..=100 if a battery supply is present.
    pub battery_percent: Option<u8>,
    /// True when plugged in and actively charging or at full charge (`Full`).
    pub battery_charging: bool,
    /// Master output volume 0..=100 if readable.
    pub volume_percent: Option<u8>,
    /// Master output mute state.
    pub volume_muted: bool,
    /// Default capture source (microphone) input gain 0..=100 if readable.
    pub mic_volume_percent: Option<u8>,
    /// Default capture source (microphone) mute state.
    pub mic_muted: bool,
    /// Display backlight brightness 0..=100 if readable.
    pub brightness_percent: Option<u8>,
    /// Whether the current host exposes writable backlight controls.
    pub can_set_brightness: bool,
    /// Whether the current host exposes volume controls.
    pub can_set_volume: bool,
    /// Whether the current host exposes microphone input gain controls.
    pub can_set_mic: bool,
    /// Short display/session description (e.g. "Gamescope", "Wayland", "X11", "Windows").
    pub session_label: String,
    /// True when running on Steam Deck hardware or a SteamOS/Gamescope handheld session.
    pub is_steam_deck: bool,
    /// True when a direct touchscreen is detected (or touch input has been observed).
    pub has_touchscreen: bool,
    /// Read-only touchscreen capability provenance (pending/unavailable/permission vs confirmed absent).
    pub touchscreen: TouchscreenReadback,
    /// Startup host display density estimate in pixels per inch (not live per-output).
    pub display_ppi: Option<f32>,
    /// Read-only verified current-output physical density for Auto root scale and diagnostics.
    pub current_output_density: CurrentOutputDensityReadback,
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct SharedAudio {
    volume_percent: Option<u8>,
    pre_mute_volume: Option<u8>,
    volume_muted: bool,
    can_control: bool,
    mic_volume_percent: Option<u8>,
    mic_muted: bool,
    can_control_mic: bool,
    last_refresh: Option<Instant>,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
#[derive(Default)]
struct PendingControls {
    refresh_audio: bool,
    set_volume: Option<u8>,
    set_mute: Option<bool>,
    set_mic_volume: Option<u8>,
    set_brightness: Option<(Option<std::path::PathBuf>, u8)>,
    ctx: Option<egui::Context>,
    shutdown: bool,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
struct ControlWorker {
    queue: Arc<(Mutex<PendingControls>, Condvar)>,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
impl ControlWorker {
    fn spawn(audio: Arc<Mutex<SharedAudio>>) -> Self {
        let queue = Arc::new((Mutex::new(PendingControls::default()), Condvar::new()));
        let worker_q = Arc::clone(&queue);
        let _ = std::thread::Builder::new()
            .name("bp-sys-ctrl".into())
            .spawn(move || loop {
                let (refresh, vol, mute, mic_vol, bright, ctx) = {
                    let (lock, cv) = &*worker_q;
                    let mut st = lock.lock().unwrap();
                    while !st.shutdown
                        && !st.refresh_audio
                        && st.set_volume.is_none()
                        && st.set_mute.is_none()
                        && st.set_mic_volume.is_none()
                        && st.set_brightness.is_none()
                    {
                        st = cv.wait(st).unwrap();
                    }
                    if st.shutdown {
                        return;
                    }
                    let refresh = std::mem::take(&mut st.refresh_audio);
                    let vol = st.set_volume.take();
                    let mute = st.set_mute.take();
                    let mic_vol = st.set_mic_volume.take();
                    let bright = st.set_brightness.take();
                    let ctx = st.ctx.take();
                    (refresh, vol, mute, mic_vol, bright, ctx)
                };

                if let Some((dir, pct)) = bright {
                    linux_set_brightness(dir.as_deref(), pct);
                }
                if let Some(pct) = vol {
                    linux_set_volume(pct);
                }
                if let Some(muted) = mute {
                    linux_set_mute(muted);
                }
                if let Some(pct) = mic_vol {
                    linux_set_mic_volume(pct);
                }
                if refresh || vol.is_some() || mute.is_some() {
                    let result = linux_read_volume();
                    // Only overwrite displayed audio state if no newer write was queued while we ran.
                    let newer_pending = {
                        let st = worker_q.0.lock().unwrap();
                        st.set_volume.is_some() || st.set_mute.is_some()
                    };
                    if !newer_pending
                        && let Ok(mut shared) = audio.lock()
                    {
                        match result {
                            Some((v, m)) => {
                                if m && v == 0 && shared.pre_mute_volume.is_some() {
                                    shared.volume_percent = shared.pre_mute_volume;
                                } else {
                                    if v > 0 {
                                        shared.pre_mute_volume = Some(v);
                                    }
                                    shared.volume_percent = Some(v);
                                }
                                shared.volume_muted = m;
                                shared.can_control = true;
                            }
                            None => {
                                shared.can_control = false;
                            }
                        }
                        shared.last_refresh = Some(Instant::now());
                    }
                }
                if refresh || mic_vol.is_some() {
                    let mic_result = linux_read_mic_volume();
                    let newer_mic_pending = {
                        let st = worker_q.0.lock().unwrap();
                        st.set_mic_volume.is_some()
                    };
                    if !newer_mic_pending
                        && let Ok(mut shared) = audio.lock()
                    {
                        match mic_result {
                            Some((v, m)) => {
                                shared.mic_volume_percent = Some(v.min(100));
                                shared.mic_muted = m;
                                shared.can_control_mic = true;
                            }
                            None => {
                                shared.mic_volume_percent = None;
                                shared.mic_muted = false;
                                shared.can_control_mic = false;
                            }
                        }
                        shared.last_refresh = Some(Instant::now());
                    }
                }
                if let Some(c) = ctx {
                    c.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        Self { queue }
    }

    fn update(&self, f: impl FnOnce(&mut PendingControls)) {
        let (lock, cv) = &*self.queue;
        let mut st = lock.lock().unwrap();
        f(&mut st);
        cv.notify_one();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
impl Drop for ControlWorker {
    fn drop(&mut self) {
        self.update(|st| st.shutdown = true);
    }
}

/// Manages TTL-cached system readings and serialized non-blocking audio/brightness adjustments.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub struct SystemMonitor {
    last_sysfs_poll: Option<Instant>,
    battery_percent: Option<u8>,
    battery_charging: bool,
    brightness_percent: Option<u8>,
    can_set_brightness: bool,
    #[cfg(target_os = "linux")]
    backlight_dir: Option<std::path::PathBuf>,
    audio: Arc<Mutex<SharedAudio>>,
    #[cfg(target_os = "linux")]
    worker: Option<ControlWorker>,
    session_label: String,
    is_steam_deck: bool,
    touchscreen_probe: TouchscreenReadback,
    runtime_touchscreen: bool,
    display_ppi_readback: StaticDisplayPpiReadback,
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
impl Default for SystemMonitor {
    fn default() -> Self {
        let host = host_hardware_info();
        Self {
            last_sysfs_poll: None,
            battery_percent: None,
            battery_charging: false,
            brightness_percent: None,
            can_set_brightness: false,
            #[cfg(target_os = "linux")]
            backlight_dir: None,
            audio: Arc::new(Mutex::new(SharedAudio::default())),
            #[cfg(target_os = "linux")]
            worker: None,
            session_label: host.session_label.clone(),
            is_steam_deck: host.is_steam_deck,
            touchscreen_probe: host.touchscreen,
            runtime_touchscreen: false,
            display_ppi_readback: host.display_ppi_readback.clone(),
        }
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
impl SystemMonitor {
    pub fn is_steam_deck(&self) -> bool {
        self.is_steam_deck
    }

    pub fn touchscreen_readback(&self) -> TouchscreenReadback {
        resolve_touchscreen_readback(
            Some(self.touchscreen_probe),
            self.runtime_touchscreen || RUNTIME_TOUCHSCREEN.load(Ordering::Relaxed),
            false,
        )
    }

    pub fn has_touchscreen(&self) -> bool {
        self.touchscreen_readback().is_detected()
    }

    pub fn display_ppi(&self) -> Option<f32> {
        self.display_ppi_readback.ppi()
    }

    pub fn current_output_density(&self) -> CurrentOutputDensityReadback {
        CurrentOutputDensityReadback::Unavailable(OutputDensityUnavailableReason::MissingProvider)
    }

    /// Latch touchscreen presence once a real touch event is observed at runtime
    /// (covers sandboxed environments where `/sys/class/input` is hidden).
    pub fn mark_touchscreen(&mut self) {
        self.runtime_touchscreen = true;
        RUNTIME_TOUCHSCREEN.store(true, Ordering::Relaxed);
    }

    #[cfg(target_os = "linux")]
    fn worker(&mut self) -> &ControlWorker {
        let audio = Arc::clone(&self.audio);
        self.worker.get_or_insert_with(|| ControlWorker::spawn(audio))
    }

    /// Return the current cached status, refreshing lightweight sysfs files at most every 15s
    /// and kicking a coalesced async audio probe when `want_audio` is true and stale (>4s).
    pub fn snapshot(&mut self, want_audio: bool, ctx: Option<&egui::Context>) -> SystemStatus {
        let now = Instant::now();
        if self.last_sysfs_poll.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(15)) {
            self.last_sysfs_poll = Some(now);
            self.refresh_sysfs();
        }
        if want_audio {
            self.maybe_refresh_audio(ctx);
        }
        let (clock, secs_until_next_minute) = local_clock_hm();
        let touchscreen = self.touchscreen_readback();
        let current_output_density = self.current_output_density();
        let audio = self.audio.lock().unwrap();
        SystemStatus {
            clock,
            secs_until_next_minute,
            battery_percent: self.battery_percent,
            battery_charging: self.battery_charging,
            volume_percent: audio.volume_percent,
            volume_muted: audio.volume_muted,
            mic_volume_percent: audio.mic_volume_percent,
            mic_muted: audio.mic_muted,
            brightness_percent: self.brightness_percent,
            can_set_brightness: self.can_set_brightness,
            can_set_volume: audio.can_control,
            can_set_mic: audio.can_control_mic,
            session_label: self.session_label.clone(),
            is_steam_deck: self.is_steam_deck,
            has_touchscreen: touchscreen.is_detected(),
            touchscreen,
            display_ppi: self.display_ppi(),
            current_output_density,
        }
    }

    /// Force a sysfs + audio refresh (e.g. when Quick Access opens).
    pub fn refresh_now(&mut self, ctx: Option<&egui::Context>) {
        self.last_sysfs_poll = Some(Instant::now());
        self.refresh_sysfs();
        if let Ok(mut audio) = self.audio.lock() {
            audio.last_refresh = None;
        }
        self.maybe_refresh_audio(ctx);
    }

    /// Adjust system master volume to `percent` (0..=100), coalesced on the control worker.
    pub fn set_volume(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.min(100);
        if let Ok(mut audio) = self.audio.lock() {
            audio.volume_percent = Some(clamped);
            if clamped > 0 {
                audio.pre_mute_volume = Some(clamped);
                audio.volume_muted = false;
            }
        }
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                st.set_volume = Some(clamped);
                if clamped > 0 {
                    st.set_mute = Some(false);
                }
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    /// Toggle system master mute, coalesced on the control worker while preserving
    /// the exact prior volume percentage across mute/unmute transitions.
    pub fn toggle_mute(&mut self, ctx: Option<egui::Context>) {
        let (target_muted, restore_vol) = if let Ok(mut audio) = self.audio.lock() {
            let SharedAudio { volume_percent, volume_muted, pre_mute_volume, .. } = &mut *audio;
            apply_mute_toggle(volume_percent, volume_muted, pre_mute_volume)
        } else {
            return;
        };
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                if let Some(pct) = restore_vol {
                    st.set_volume = Some(pct);
                }
                st.set_mute = Some(target_muted);
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (target_muted, restore_vol, ctx);
        }
    }

    /// Adjust default microphone input gain to `percent` (0..=100), coalesced on the control worker.
    pub fn set_mic_volume(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.min(100);
        if let Ok(mut audio) = self.audio.lock() {
            audio.mic_volume_percent = Some(clamped);
            audio.mic_muted = clamped == 0;
        }
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                st.set_mic_volume = Some(clamped);
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    /// Adjust display backlight brightness (5..=100), coalesced on the control worker.
    pub fn set_brightness(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.clamp(5, 100);
        self.brightness_percent = Some(clamped);
        #[cfg(target_os = "linux")]
        {
            let dir = self.backlight_dir.clone();
            self.worker().update(|st| {
                st.set_brightness = Some((dir, clamped));
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    fn refresh_sysfs(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some((pct, charging)) = linux_read_battery() {
                self.battery_percent = Some(pct);
                self.battery_charging = charging;
            } else {
                self.battery_percent = None;
                self.battery_charging = false;
            }
            if let Some((dir, pct, writable)) = linux_read_backlight() {
                self.backlight_dir = Some(dir);
                self.brightness_percent = Some(pct);
                self.can_set_brightness = writable;
            } else {
                self.backlight_dir = None;
                self.brightness_percent = None;
                self.can_set_brightness = false;
            }
        }
    }

    fn maybe_refresh_audio(&mut self, ctx: Option<&egui::Context>) {
        #[cfg(target_os = "linux")]
        {
            let stale = self
                .audio
                .lock()
                .ok()
                .is_none_or(|a| a.last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_secs(4)));
            if stale {
                let ctx = ctx.cloned();
                self.worker().update(|st| {
                    st.refresh_audio = true;
                    if let Some(c) = ctx {
                        st.ctx = Some(c);
                    }
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }
}

fn detect_session_label() -> String {
    #[cfg(target_os = "linux")]
    {
        if gamescope_session() {
            return "Gamescope".into();
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return "Wayland".into();
        }
        if std::env::var_os("DISPLAY").is_some() {
            return "X11".into();
        }
        "Linux".into()
    }
    #[cfg(windows)]
    {
        "Windows".into()
    }
    #[cfg(target_os = "macos")]
    {
        "macOS".into()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        std::env::consts::OS.into()
    }
}

/// Read a small UTF-8 file (capped to avoid unbounded reads from unexpected files).
#[cfg(target_os = "linux")]
fn read_small_text(path: &std::path::Path, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Read a small UTF-8 file (capped to `max_bytes`), preserving `std::io::ErrorKind`
/// so permission denials and missing sysfs capability files are not collapsed to absence.
#[cfg(any(target_os = "linux", test))]
fn read_small_text_io(path: &std::path::Path, max_bytes: usize) -> std::io::Result<String> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    f.take(max_bytes as u64).read_to_end(&mut buf)?;
    String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

/// Read a small binary file (capped to `max_bytes`).
#[cfg(target_os = "linux")]
fn read_small_bytes(path: &std::path::Path, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(512));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn parse_env_bool(key: &str) -> Option<bool> {
    let val = std::env::var(key).ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Pure Steam Deck / handheld session detector for deterministic unit testing.
pub(crate) fn detect_steam_deck_from(
    env_override: Option<bool>,
    dmi_vendor: Option<&str>,
    dmi_product: Option<&str>,
    dmi_board: Option<&str>,
    dmi_family: Option<&str>,
    gamescope_session: bool,
    os_release: Option<&str>,
) -> bool {
    if let Some(forced) = env_override {
        return forced;
    }
    let vendor_is_valve = dmi_vendor.is_some_and(|v| v.trim().to_ascii_lowercase().contains("valve"));
    if vendor_is_valve {
        let is_deck_model = [dmi_product, dmi_board]
            .into_iter()
            .flatten()
            .any(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "jupiter" | "galileo"));
        let is_deck_family = dmi_family.is_some_and(|f| {
            let low = f.trim().to_ascii_lowercase();
            low.contains("steam deck") || low.contains("aerith") || low.contains("sephiroth")
        });
        if is_deck_model || is_deck_family {
            return true;
        }
    }
    if gamescope_session {
        return true;
    }
    if let Some(text) = os_release {
        for line in text.lines() {
            let line = line.trim();
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if (k == "ID" && v.eq_ignore_ascii_case("steamos"))
                    || (k == "VARIANT_ID" && v.eq_ignore_ascii_case("steamdeck"))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn deck_override() -> Option<bool> {
    parse_env_bool("AURORA_STEAM_DECK")
        .or_else(|| parse_env_bool("STEAM_DECK"))
        .or_else(|| parse_env_bool("SteamDeck"))
}

#[cfg(target_os = "linux")]
fn gamescope_session() -> bool {
    #[cfg(target_arch = "aarch64")]
    let marker = client::odin_display::gamescope_display_present();
    #[cfg(not(target_arch = "aarch64"))]
    let marker = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some();
    marker
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v.to_ascii_lowercase().contains("gamescope"))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn initial_deck_mode() -> bool {
    // Startup precedes the first frame. Keep session and explicit overrides
    // available without touching DMI, /etc or a display driver on the UI.
    deck_override().unwrap_or_else(gamescope_session)
}

/// Detect whether Aurora is running on Steam Deck hardware or a SteamOS/Gamescope session.
/// Works in both Game Mode (Gamescope) and Desktop Mode (KDE Plasma), including inside Flatpak.
pub fn detect_steam_deck() -> bool {
    let env_override = deck_override();
    #[cfg(target_os = "linux")]
    {
        let dmi = std::path::Path::new("/sys/devices/virtual/dmi/id");
        let vendor = read_small_text(&dmi.join("sys_vendor"), 256);
        let product = read_small_text(&dmi.join("product_name"), 256);
        let board = read_small_text(&dmi.join("board_name"), 256);
        let family = read_small_text(&dmi.join("product_family"), 256);
        let gamescope = gamescope_session();
        let os_release = read_small_text(std::path::Path::new("/run/host/os-release"), 8192)
            .or_else(|| read_small_text(std::path::Path::new("/etc/os-release"), 8192));
        detect_steam_deck_from(
            env_override,
            vendor.as_deref(),
            product.as_deref(),
            board.as_deref(),
            family.as_deref(),
            gamescope,
            os_release.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        detect_steam_deck_from(env_override, None, None, None, None, false, None)
    }
}

/// Test whether `bit` is set in a Linux sysfs space-separated hex bitmask
/// (MSB word first, `word_bits` per word: 64 on 64-bit kernels, 32 on 32-bit kernels).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn hex_bitmask_has_bit(mask: &str, bit: usize, word_bits: usize) -> bool {
    if word_bits == 0 {
        return false;
    }
    let words: Vec<&str> = mask.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let word_idx_from_lsb = bit / word_bits;
    if word_idx_from_lsb >= words.len() {
        return false;
    }
    let word_str = words[words.len() - 1 - word_idx_from_lsb];
    let Ok(val) = u64::from_str_radix(word_str, 16) else {
        return false;
    };
    let shift = bit % word_bits;
    shift < 64 && ((val >> shift) & 1) != 0
}

/// Determine whether a Linux `/sys/class/input/inputN` device is a direct touchscreen
/// (excluding indirect trackpads and pen-only graphics tablets).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_input_has_touchscreen(
    properties_hex: &str,
    ev_hex: &str,
    abs_hex: &str,
    key_hex: &str,
    word_bits: usize,
) -> bool {
    const INPUT_PROP_DIRECT: usize = 1;
    const EV_ABS: usize = 3;
    const ABS_MT_POSITION_X: usize = 0x35;
    const BTN_TOOL_PEN: usize = 0x140;
    const BTN_TOUCH: usize = 0x14a;

    if !hex_bitmask_has_bit(properties_hex, INPUT_PROP_DIRECT, word_bits)
        || !hex_bitmask_has_bit(ev_hex, EV_ABS, word_bits)
    {
        return false;
    }
    let has_mt = hex_bitmask_has_bit(abs_hex, ABS_MT_POSITION_X, word_bits);
    let has_touch = hex_bitmask_has_bit(key_hex, BTN_TOUCH, word_bits);
    let is_pen = hex_bitmask_has_bit(key_hex, BTN_TOOL_PEN, word_bits);
    has_mt || (has_touch && !is_pen)
}

/// Validate that a Linux sysfs capability mask is non-empty and consists only of hex words.
#[cfg(any(target_os = "linux", test))]
fn is_valid_hex_bitmask(mask: &str) -> bool {
    let mut words = mask.split_whitespace().peekable();
    if words.peek().is_none() {
        return false;
    }
    words.all(|w| !w.is_empty() && u64::from_str_radix(w, 16).is_ok())
}

/// Classification of one `/sys/class/input/inputN` device's capability files.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputDeviceTouchProbe {
    DirectTouchscreen,
    NotTouchscreen,
    PermissionDenied,
    UnreadableCapabilities,
}

/// Classify one input device's read-only sysfs capability files without collapsing
/// `PermissionDenied`, missing files, or malformed bitmasks into `NotTouchscreen`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_input_device_files(
    properties: Result<&str, std::io::ErrorKind>,
    ev: Result<&str, std::io::ErrorKind>,
    abs: Result<&str, std::io::ErrorKind>,
    key: Result<&str, std::io::ErrorKind>,
    word_bits: usize,
) -> InputDeviceTouchProbe {
    use std::io::ErrorKind;

    const INPUT_PROP_DIRECT: usize = 1;
    const EV_ABS: usize = 3;
    const ABS_MT_POSITION_X: usize = 0x35;
    const BTN_TOOL_PEN: usize = 0x140;
    const BTN_TOUCH: usize = 0x14a;

    let props = match properties {
        Ok(text) if is_valid_hex_bitmask(text) => text,
        Err(ErrorKind::PermissionDenied) => return InputDeviceTouchProbe::PermissionDenied,
        _ => return InputDeviceTouchProbe::UnreadableCapabilities,
    };
    let ev_text = match ev {
        Ok(text) if is_valid_hex_bitmask(text) => text,
        Err(ErrorKind::PermissionDenied) => return InputDeviceTouchProbe::PermissionDenied,
        _ => return InputDeviceTouchProbe::UnreadableCapabilities,
    };
    if !hex_bitmask_has_bit(props, INPUT_PROP_DIRECT, word_bits)
        || !hex_bitmask_has_bit(ev_text, EV_ABS, word_bits)
    {
        return InputDeviceTouchProbe::NotTouchscreen;
    }

    let abs_state = match abs {
        Ok(text) if is_valid_hex_bitmask(text) => {
            if hex_bitmask_has_bit(text, ABS_MT_POSITION_X, word_bits) {
                return InputDeviceTouchProbe::DirectTouchscreen;
            }
            Ok(())
        }
        Err(ErrorKind::PermissionDenied) => Err(InputDeviceTouchProbe::PermissionDenied),
        _ => Err(InputDeviceTouchProbe::UnreadableCapabilities),
    };
    let key_state = match key {
        Ok(text) if is_valid_hex_bitmask(text) => {
            let has_touch = hex_bitmask_has_bit(text, BTN_TOUCH, word_bits);
            let is_pen = hex_bitmask_has_bit(text, BTN_TOOL_PEN, word_bits);
            if has_touch && !is_pen {
                return InputDeviceTouchProbe::DirectTouchscreen;
            }
            Ok(())
        }
        Err(ErrorKind::PermissionDenied) => Err(InputDeviceTouchProbe::PermissionDenied),
        _ => Err(InputDeviceTouchProbe::UnreadableCapabilities),
    };

    match (abs_state, key_state) {
        (Ok(()), Ok(())) => InputDeviceTouchProbe::NotTouchscreen,
        (Err(InputDeviceTouchProbe::PermissionDenied), _)
        | (_, Err(InputDeviceTouchProbe::PermissionDenied)) => {
            InputDeviceTouchProbe::PermissionDenied
        }
        _ => InputDeviceTouchProbe::UnreadableCapabilities,
    }
}

/// Aggregate enumerated sysfs input device probes into a truthful [`TouchscreenReadback`].
#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_touchscreen_inventory(
    env_override: Option<bool>,
    is_steam_deck: bool,
    inventory: Result<&[InputDeviceTouchProbe], std::io::ErrorKind>,
) -> TouchscreenReadback {
    if let Some(forced) = env_override {
        return if forced {
            TouchscreenReadback::Detected(TouchscreenSource::EnvOverride)
        } else {
            TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::EnvOverride)
        };
    }
    match inventory {
        Ok(devices) => {
            if devices.contains(&InputDeviceTouchProbe::DirectTouchscreen) {
                return TouchscreenReadback::Detected(TouchscreenSource::SysfsInput);
            }
            if is_steam_deck {
                return TouchscreenReadback::Detected(TouchscreenSource::SteamDeckProfile);
            }
            if devices.contains(&InputDeviceTouchProbe::PermissionDenied) {
                return TouchscreenReadback::Unavailable(
                    TouchscreenUnavailableReason::PermissionDenied,
                );
            }
            if devices.contains(&InputDeviceTouchProbe::UnreadableCapabilities) {
                return TouchscreenReadback::Unavailable(
                    TouchscreenUnavailableReason::UnreadableCapabilities,
                );
            }
            if devices.is_empty() {
                return TouchscreenReadback::Unavailable(
                    TouchscreenUnavailableReason::EmptyInventory,
                );
            }
            TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::SysfsInput)
        }
        Err(kind) => {
            if is_steam_deck {
                return TouchscreenReadback::Detected(TouchscreenSource::SteamDeckProfile);
            }
            let reason = match kind {
                std::io::ErrorKind::PermissionDenied => {
                    TouchscreenUnavailableReason::PermissionDenied
                }
                std::io::ErrorKind::NotFound => TouchscreenUnavailableReason::NoProvider,
                _ => TouchscreenUnavailableReason::UnreadableCapabilities,
            };
            TouchscreenReadback::Unavailable(reason)
        }
    }
}

/// Read-only `/sys/class/input` touchscreen probe rooted at `input_root`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn detect_touchscreen_readback_in_dir(
    input_root: &std::path::Path,
    env_override: Option<bool>,
    is_steam_deck: bool,
    word_bits: usize,
) -> TouchscreenReadback {
    const INPUT_PROP_DIRECT: usize = 1;
    const EV_ABS: usize = 3;

    if env_override.is_some() {
        return classify_touchscreen_inventory(env_override, is_steam_deck, Ok(&[]));
    }
    let entries = match std::fs::read_dir(input_root) {
        Ok(entries) => entries,
        Err(err) => return classify_touchscreen_inventory(None, is_steam_deck, Err(err.kind())),
    };
    let mut probes = Vec::new();
    for entry_res in entries {
        let entry = match entry_res {
            Ok(entry) => entry,
            Err(err) => {
                probes.push(if err.kind() == std::io::ErrorKind::PermissionDenied {
                    InputDeviceTouchProbe::PermissionDenied
                } else {
                    InputDeviceTouchProbe::UnreadableCapabilities
                });
                continue;
            }
        };
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.starts_with("input") || s.len() <= 5 || !s[5..].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dir = entry.path();
        let props = read_small_text_io(&dir.join("properties"), 256);
        let ev = read_small_text_io(&dir.join("capabilities/ev"), 256);
        let needs_abs_key = props.as_deref().is_ok_and(|p| {
            is_valid_hex_bitmask(p) && hex_bitmask_has_bit(p, INPUT_PROP_DIRECT, word_bits)
        }) && ev.as_deref().is_ok_and(|e| {
            is_valid_hex_bitmask(e) && hex_bitmask_has_bit(e, EV_ABS, word_bits)
        });
        let (abs, key) = if needs_abs_key {
            (
                read_small_text_io(&dir.join("capabilities/abs"), 512),
                read_small_text_io(&dir.join("capabilities/key"), 1024),
            )
        } else {
            (Ok(String::from("0")), Ok(String::from("0")))
        };
        let probe = classify_input_device_files(
            props.as_deref().map_err(|e| e.kind()),
            ev.as_deref().map_err(|e| e.kind()),
            abs.as_deref().map_err(|e| e.kind()),
            key.as_deref().map_err(|e| e.kind()),
            word_bits,
        );
        if probe == InputDeviceTouchProbe::DirectTouchscreen {
            return TouchscreenReadback::Detected(TouchscreenSource::SysfsInput);
        }
        probes.push(probe);
    }
    classify_touchscreen_inventory(None, is_steam_deck, Ok(&probes))
}

/// Detect direct touchscreen capability with truthful read-only provenance.
pub fn detect_touchscreen_readback(is_steam_deck: bool) -> TouchscreenReadback {
    let env_override = parse_env_bool("AURORA_TOUCHSCREEN");
    #[cfg(target_os = "linux")]
    {
        detect_touchscreen_readback_in_dir(
            std::path::Path::new("/sys/class/input"),
            env_override,
            is_steam_deck,
            usize::BITS as usize,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Some(forced) = env_override {
            if forced {
                TouchscreenReadback::Detected(TouchscreenSource::EnvOverride)
            } else {
                TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::EnvOverride)
            }
        } else if is_steam_deck {
            TouchscreenReadback::Detected(TouchscreenSource::SteamDeckProfile)
        } else {
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::NoProvider)
        }
    }
}

/// Detect whether a direct touchscreen is attached (or Steam Deck hardware is present).
pub fn detect_touchscreen(is_steam_deck: bool) -> bool {
    detect_touchscreen_readback(is_steam_deck).is_detected()
}

/// Parse physical display density (PPI) from a standard 128+ byte EDID block.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_edid_ppi(edid: &[u8]) -> Option<f32> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    // Detailed Timing Descriptor 0 (bytes 54..72): native pixel size & millimeter dimensions.
    let pixel_clock = u16::from_le_bytes([edid[54], edid[55]]);
    if pixel_clock != 0 {
        let px_w = u32::from(edid[56]) | (u32::from(edid[58] & 0xF0) << 4);
        let px_h = u32::from(edid[59]) | (u32::from(edid[61] & 0xF0) << 4);
        let mm_w = u32::from(edid[66]) | (u32::from(edid[68] & 0xF0) << 4);
        let mm_h = u32::from(edid[67]) | (u32::from(edid[68] & 0x0F) << 8);
        let (mm_w, mm_h) = if mm_w > 0 && mm_h > 0 {
            (mm_w as f32, mm_h as f32)
        } else if edid[21] > 0 && edid[22] > 0 {
            (f32::from(edid[21]) * 10.0, f32::from(edid[22]) * 10.0)
        } else {
            return None;
        };
        if px_w >= 320 && px_h >= 240 && mm_w >= 40.0 && mm_h >= 40.0 {
            let ppi_x = px_w as f32 / (mm_w / 25.4);
            let ppi_y = px_h as f32 / (mm_h / 25.4);
            let ppi = (ppi_x + ppi_y) * 0.5;
            if (45.0..=500.0).contains(&ppi) {
                return Some(ppi);
            }
        }
    }
    None
}

/// Detect startup host physical display PPI with non-live provenance.
pub fn detect_display_ppi_readback(is_steam_deck: bool) -> StaticDisplayPpiReadback {
    if let Ok(raw) = std::env::var("AURORA_DISPLAY_PPI")
        && let Ok(v) = raw.trim().parse::<f32>()
        && (45.0..=500.0).contains(&v)
    {
        return StaticDisplayPpiReadback::Available {
            ppi: v,
            source: StaticDisplayPpiSource::EnvOverride,
        };
    }
    #[cfg(target_os = "linux")]
    {
        let mut fallback_ppi: Option<(f32, String)> = None;
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if !s.starts_with("card") || !s.contains('-') {
                    continue;
                }
                let dir = entry.path();
                let status = read_small_text(&dir.join("status"), 64).unwrap_or_default();
                if !status.trim().eq_ignore_ascii_case("connected") {
                    continue;
                }
                let enabled = read_small_text(&dir.join("enabled"), 64).unwrap_or_default();
                if !enabled.trim().eq_ignore_ascii_case("enabled") {
                    continue;
                }
                let Some(edid) = read_small_bytes(&dir.join("edid"), 512) else {
                    continue;
                };
                let Some(ppi) = parse_edid_ppi(&edid) else {
                    continue;
                };
                let connector = s.split_once('-').map_or(s, |(_, c)| c).to_owned();
                // Prefer built-in panel (eDP / DSI) if present; otherwise remember first connected display.
                if s.contains("-eDP-") || s.contains("-DSI-") {
                    return StaticDisplayPpiReadback::Available {
                        ppi,
                        source: StaticDisplayPpiSource::InitialInternalEdid { connector },
                    };
                }
                fallback_ppi.get_or_insert((ppi, connector));
            }
        }
        if let Some((ppi, connector)) = fallback_ppi {
            return StaticDisplayPpiReadback::Available {
                ppi,
                source: StaticDisplayPpiSource::InitialExternalEdid { connector },
            };
        }
    }
    // Steam Deck LCD (7.0", 215 PPI) and OLED (7.4", 204 PPI) fallback when EDID is unavailable.
    if is_steam_deck {
        StaticDisplayPpiReadback::Available {
            ppi: 210.0,
            source: StaticDisplayPpiSource::SteamDeckEstimate,
        }
    } else {
        StaticDisplayPpiReadback::Unavailable
    }
}

/// Detect physical display PPI (Linux DRM EDID, falling back to Steam Deck panel density).
pub fn detect_display_ppi(is_steam_deck: bool) -> Option<f32> {
    detect_display_ppi_readback(is_steam_deck).ppi()
}

/// Format local wall-clock time as `HH:MM` and return seconds remaining until the next minute.
pub fn local_clock_hm() -> (String, u64) {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" { fn tzset(); }
        // Same read-only cache refresh and missing-zone guard as the actor.
        if std::env::var_os("TZ").is_none() && std::fs::metadata("/etc/localtime").is_err() {
            return ("--:--".into(),60);
        }
        // SAFETY: libc refreshes its own cache, no host or environment writes.
        unsafe { tzset(); }
        let sample=(|| {
            let unix=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            let t=libc::time_t::try_from(unix).ok()?;
            let mut tm=std::mem::MaybeUninit::<libc::tm>::uninit();
            let tm=unsafe {
                if libc::localtime_r(&t,tm.as_mut_ptr()).is_null(){return None;}
                tm.assume_init()
            };
            Some((tm.tm_hour,tm.tm_min,tm.tm_sec))
        })();
        return linux_clock_sample(sample);
    }
    #[cfg(windows)]
    {
        let mut st = windows_sys::Win32::Foundation::SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe {
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st);
        }
        let h = st.wHour.min(23);
        let m = st.wMinute.min(59);
        let s = u64::from(st.wSecond.min(59));
        return (format!("{h:02}:{m:02}"), (60 - s).max(1));
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let secs_in_day = unix % 86_400;
        let h = secs_in_day / 3600;
        let m = (secs_in_day % 3600) / 60;
        let s = secs_in_day % 60;
        (format!("{h:02}:{m:02}"), (60 - s).max(1))
    }
}

#[cfg(any(target_os = "linux",test))]
fn linux_clock_sample(sample:Option<(i32,i32,i32)>)->(String,u64) {
    if let Some((h,m,s))=sample && (0..24).contains(&h) && (0..60).contains(&m)
        && (0..=60).contains(&s) {
        return (format!("{h:02}:{m:02}"),60-s.min(59) as u64);
    }
    ("--:--".into(),60)
}

#[test]
fn w53_linux_schedule_clock_unknown_and_cross_midnight_readback() {
    use crate::builtin::downloads::{admits_update,next_update_check};
    let window=(22,6);
    let (before,wait)=linux_clock_sample(Some((23,59,59)));
    assert!(admits_update(Some(window),&before));
    assert_eq!(next_update_check(window,&before,wait),Some(1));
    let (after,wait)=linux_clock_sample(Some((6,0,0)));
    assert!(!admits_update(Some(window),&after));
    assert_eq!(next_update_check(window,&after,wait),Some(3600));
    let (unknown,wait)=linux_clock_sample(None);
    assert_eq!((&unknown[..],wait),("--:--",60));
    assert!(!admits_update(Some(window),&unknown));
    assert!(next_update_check(window,&unknown,wait).is_none());
}

/// Parse an `HH:MM` clock string into minute of day (`0..1440`).
pub(crate) fn parse_hm_to_minute_of_day(clock_hm: &str) -> Option<u16> {
    let (h, m) = clock_hm.split_once(':')?;
    let hh: u16 = h.trim().parse().ok()?;
    let mm: u16 = m.trim().parse().ok()?;
    (hh < 24 && mm < 60).then_some(hh * 60 + mm)
}

/// Current local wall-clock minute of day (`0..1440`).
pub(crate) fn local_minute_of_day() -> u16 {
    let (hm, _) = local_clock_hm();
    parse_hm_to_minute_of_day(&hm).unwrap_or(0)
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_battery() -> Option<(u8, bool)> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut best: Option<(u8, bool)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if !kind.trim().eq_ignore_ascii_case("battery") {
            continue;
        }
        // Skip peripheral/controller batteries (they expose scope = Device).
        let scope = std::fs::read_to_string(path.join("scope")).unwrap_or_default();
        if scope.trim().eq_ignore_ascii_case("device") {
            continue;
        }
        if std::fs::read_to_string(path.join("present")).is_ok_and(|v| v.trim() == "0") {
            continue;
        }
        let Ok(cap_str) = std::fs::read_to_string(path.join("capacity")) else { continue };
        let status_str = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        if let Some(parsed) = parse_battery_reading(&cap_str, &status_str) {
            best = Some(parsed);
            break;
        }
    }
    best
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_battery_reading(capacity: &str, status: &str) -> Option<(u8, bool)> {
    let pct = capacity.trim().parse::<u8>().ok().filter(|p| *p <= 100)?;
    let trimmed = status.trim();
    let charging = trimmed.eq_ignore_ascii_case("charging") || trimmed.eq_ignore_ascii_case("full");
    Some((pct, charging))
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_backlight() -> Option<(std::path::PathBuf, u8, bool)> {
    let entries = std::fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(cur) = std::fs::read_to_string(path.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(())
        else {
            continue;
        };
        let Ok(max) = std::fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(())
        else {
            continue;
        };
        if max == 0 {
            continue;
        }
        let pct = scale_brightness_percent(cur, max);
        let direct_writable = std::fs::OpenOptions::new().write(true).open(path.join("brightness")).is_ok();
        let can_set = direct_writable || command_exists("brightnessctl");
        return Some((path, pct, can_set));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_brightness(dir: Option<&std::path::Path>, percent: u8) {
    let clamped = percent.clamp(5, 100);
    if let Some(path) = dir
        && let Ok(max_s) = std::fs::read_to_string(path.join("max_brightness"))
        && let Ok(max) = max_s.trim().parse::<u64>()
        && max > 0
    {
        let raw = ((u64::from(clamped) * max) / 100).max(1).min(max);
        if std::fs::write(path.join("brightness"), raw.to_string()).is_ok() {
            return;
        }
    }
    let _ = std::process::Command::new("brightnessctl")
        .args(["set", &format!("{clamped}%")])
        .output();
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn scale_brightness_percent(current: u64, max: u64) -> u8 {
    if max == 0 {
        return 100;
    }
    let cur = u128::from(current.min(max));
    let max = u128::from(max);
    ((cur * 100 + max / 2) / max).min(100) as u8
}

#[cfg(target_os = "linux")]
fn command_exists(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file())
    })
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_volume() -> Option<(u8, bool)> {
    if let Ok(out) = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        && out.status.success()
        && let Some(parsed) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(parsed);
    }
    if let Ok(vol_out) = std::process::Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        && vol_out.status.success()
        && let Some(vol) = parse_pactl_volume(&String::from_utf8_lossy(&vol_out.stdout))
    {
        let muted = std::process::Command::new("pactl")
            .args(["get-sink-mute", "@DEFAULT_SINK@"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("yes"));
        return Some((vol, muted));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_volume(percent: u8) {
    let pct = percent.min(100);
    let ok = std::process::Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{pct}%")])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        if pct > 0 {
            let _ = std::process::Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                .status();
        }
        return;
    }
    let _ = std::process::Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{pct}%")])
        .status();
    if pct > 0 {
        let _ = std::process::Command::new("pactl")
            .args(["set-sink-mute", "@DEFAULT_SINK@", "0"])
            .status();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_mute(muted: bool) {
    let val = if muted { "1" } else { "0" };
    let ok = std::process::Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", val])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::process::Command::new("pactl")
            .args(["set-sink-mute", "@DEFAULT_SINK@", val])
            .status();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_mic_volume() -> Option<(u8, bool)> {
    if let Ok(out) = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SOURCE@"])
        .output()
        && out.status.success()
        && let Some(parsed) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(parsed);
    }
    if let Ok(vol_out) = std::process::Command::new("pactl")
        .args(["get-source-volume", "@DEFAULT_SOURCE@"])
        .output()
        && vol_out.status.success()
        && let Some(vol) = parse_pactl_volume(&String::from_utf8_lossy(&vol_out.stdout))
    {
        let muted = std::process::Command::new("pactl")
            .args(["get-source-mute", "@DEFAULT_SOURCE@"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_pactl_mute(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or(false);
        return Some((vol, muted));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_mic_volume(percent: u8) {
    let pct = percent.min(100);
    let mute_flag = if pct == 0 { "1" } else { "0" };
    let ok = std::process::Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SOURCE@", &format!("{pct}%")])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        let _ = std::process::Command::new("wpctl")
            .args(["set-mute", "@DEFAULT_AUDIO_SOURCE@", mute_flag])
            .status();
        return;
    }
    let _ = std::process::Command::new("pactl")
        .args(["set-source-volume", "@DEFAULT_SOURCE@", &format!("{pct}%")])
        .status();
    let _ = std::process::Command::new("pactl")
        .args(["set-source-mute", "@DEFAULT_SOURCE@", mute_flag])
        .status();
}

/// Parse `wpctl get-volume @DEFAULT_AUDIO_SINK@` / `@DEFAULT_AUDIO_SOURCE@` output, e.g. `"Volume: 0.72 [MUTED]"`.
#[cfg(any(all(target_os = "linux", not(target_arch = "aarch64")), test))]
pub(crate) fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let line = output.lines().next()?.trim();
    let rest = line.strip_prefix("Volume:")?.trim();
    let mut parts = rest.split_whitespace();
    let ratio: f32 = parts.next()?.parse().ok()?;
    if !ratio.is_finite() || ratio < 0.0 {
        return None;
    }
    let pct = (ratio * 100.0).round().clamp(0.0, 100.0) as u8;
    let muted = rest.to_ascii_uppercase().contains("MUTED");
    Some((pct, muted))
}

/// Parse `pactl get-sink-volume` / `get-source-volume` output, e.g. `"Volume: front-left: 45875 /  70% / -9.3 dB"`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_pactl_volume(output: &str) -> Option<u8> {
    for token in output.split_whitespace() {
        if let Some(num) = token.strip_suffix('%')
            && let Ok(v) = num.parse::<u16>()
        {
            return Some(v.min(100) as u8);
        }
    }
    None
}

/// Parse `pactl get-sink-mute` / `get-source-mute` output (e.g. `"Mute: yes"` or `"Mute: no"`).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_pactl_mute(output: &str) -> Option<bool> {
    let line = output.lines().next()?.trim();
    let val = line.strip_prefix("Mute:")?.trim();
    if val.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if val.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

/// Toggle mute while preserving the exact prior non-zero volume percentage.
/// Returns `(new_muted, volume_to_restore)` where `volume_to_restore` is `Some(pct)`
/// when unmuting recovers a saved volume after the backend reported `0%` while muted.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
pub(crate) fn apply_mute_toggle(
    volume_percent: &mut Option<u8>,
    volume_muted: &mut bool,
    pre_mute_volume: &mut Option<u8>,
) -> (bool, Option<u8>) {
    if !*volume_muted {
        if let Some(pct) = *volume_percent
            && pct > 0
        {
            *pre_mute_volume = Some(pct.min(100));
        }
        *volume_muted = true;
        (true, None)
    } else {
        *volume_muted = false;
        let zero_or_missing = volume_percent.is_none_or(|v| v == 0);
        if zero_or_missing
            && let Some(prior) = *pre_mute_volume
        {
            let clamped = prior.min(100);
            *volume_percent = Some(clamped);
            return (false, Some(clamped));
        }
        (false, None)
    }
}

fn sanitize_audio_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(96)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn is_raw_audio_node_name(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    let low = text.to_ascii_lowercase();
    low.starts_with("alsa_output.")
        || low.starts_with("alsa_input.")
        || low.starts_with("alsa_card.")
        || low.starts_with("bluez_output.")
        || low.starts_with("bluez_sink.")
        || low.starts_with("pipewire")
        || low.starts_with("auto_null")
        || low.starts_with("[out]")
        || low.contains("hifi__")
        || low.contains("__sink")
        || low.contains("platform-sound")
        || low.contains(".analog-")
        || low.contains(".hdmi-")
        || low.contains(".iec958-")
        || (!text.contains(' ') && (text.contains('_') || text.contains('.')))
}

fn has_dp_token(low: &str) -> bool {
    low.contains("displayport")
        || low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
            tok == "dp"
                || (tok.starts_with("dp")
                    && tok.len() <= 4
                    && tok[2..].bytes().all(|b| b.is_ascii_digit()))
        })
}

fn is_generic_audio_desc(desc_low: &str) -> bool {
    matches!(
        desc_low,
        "speaker"
            | "speakers"
            | "built-in"
            | "built-in audio"
            | "built-in speaker"
            | "built-in speakers"
            | "internal speaker"
            | "internal speakers"
            | "built-in audio analog stereo"
            | "built-in audio digital stereo (hdmi)"
            | "headphones"
            | "headphone"
            | "headset"
            | "hdmi"
            | "displayport"
            | "hdmi / displayport"
            | "bluetooth"
            | "bluetooth audio"
            | "usb audio"
            | "dummy output"
            | "auto null"
    )
}

fn humanize_audio_fallback(node_name: &str) -> String {
    let mut s = node_name.trim();
    for prefix in ["alsa_output.", "alsa_input.", "alsa_card.", "bluez_output.", "bluez_sink."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    for suffix in ["__sink", "_sink", ".sink", "-sink"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            s = rest;
            break;
        }
    }
    let replaced: String = s
        .chars()
        .map(|c| if matches!(c, '_' | '.') { ' ' } else { c })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Map raw ALSA/PipeWire sink names and descriptions to concise human-readable
/// localized device labels with a clean fallback.
pub(crate) fn friendly_audio_sink_name_for_lang(
    desc: Option<&str>,
    node_name: &str,
    lang: i18n::Lang,
) -> String {
    use crate::bigpicture::system::accessibility::label_for;
    let clean_desc = desc.map(sanitize_audio_label).unwrap_or_default();
    let clean_node = sanitize_audio_label(node_name);
    let desc_is_raw = is_raw_audio_node_name(&clean_desc);
    let desc_low = clean_desc.to_ascii_lowercase();
    let custom_desc = !desc_is_raw && !is_generic_audio_desc(&desc_low);

    // Preserve genuinely descriptive user-facing hardware names (e.g. "Sony WH-1000XM5").
    if custom_desc {
        return clean_desc;
    }

    let combined = format!("{clean_node} {clean_desc}").to_ascii_lowercase();

    if combined.contains("bluez")
        || combined.contains("bluetooth")
        || combined.contains("a2dp")
        || combined.contains("hfp")
        || combined.contains("hsp")
    {
        return label_for!(lang, t!("Bluetooth Audio")).to_owned();
    }
    if combined.contains("hdmi") || has_dp_token(&combined) {
        return "HDMI / DisplayPort".to_owned();
    }
    if combined.contains("headphone")
        || combined.contains("headset")
        || combined.contains("earpiece")
        || combined.contains("jack")
        || combined.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "phones")
    {
        return label_for!(lang, t!("Headphones")).to_owned();
    }
    if combined.contains("usb") {
        return label_for!(lang, t!("USB Audio|audio_sink")).to_owned();
    }
    if combined.contains("auto_null")
        || combined.contains("dummy")
        || combined.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "null")
    {
        return label_for!(lang, t!("Dummy Output")).to_owned();
    }
    if combined.contains("speaker")
        || combined.contains("internal")
        || combined.contains("built-in")
        || combined.contains("builtin")
        || combined.contains("platform-sound")
        || combined.contains("analog-stereo")
        || combined.contains("analog-output")
    {
        return label_for!(lang, t!("Built-in Speakers")).to_owned();
    }

    let fallback = if !clean_desc.is_empty() && !desc_is_raw {
        clean_desc
    } else {
        humanize_audio_fallback(&clean_node)
    };
    if fallback.is_empty() {
        label_for!(lang, t!("Audio Output")).to_owned()
    } else {
        fallback
    }
}

/// Map raw ALSA/PipeWire sink names using the currently active UI language.
pub(crate) fn friendly_audio_sink_name(desc: Option<&str>, node_name: &str) -> String {
    friendly_audio_sink_name_for_lang(desc, node_name, i18n::language())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn density_output_fixture() -> serde_json::Value {
        serde_json::json!([{
            "id": 15, "name": "DSI-1", "active": true, "power": true,
            "transform": "90",
            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000}
        }])
    }

    fn density_drm_fixture() -> DrmDensityRead {
        DrmDensityRead { mode: (1080, 1920, 120001), millimeters: (87, 154) }
    }

    #[test]
    fn m33j_current_dsi_density_proves_no_edid_panel_and_preserves_rotation() {
        let before = DensityOutputTarget::from_outputs(&density_output_fixture()).unwrap();
        let after = DensityOutputTarget::from_outputs(&density_output_fixture()).unwrap();
        let CurrentOutputDensityReadback::Verified(read) =
            before.readback(&after, Some(density_drm_fixture()), 8) else {
                panic!("matching live DSI connector, panel dimensions and mode should prove density");
            };
        assert_eq!(read.output, VerifiedOutputIdentity {
            generation: 8, connector: "DSI-1".into(), output_node: Some(15),
            mode_px: (1080, 1920), rotation: OutputRotation::Rotate90,
        });
        assert_eq!(read.output.oriented_mode_px(), (1920, 1080));
        assert!((315.0..316.5).contains(&read.ppi));
    }

    #[test]
    fn m33j_density_rejects_missing_or_implausible_physical_sizes() {
        use CurrentOutputDensityReadback::Unavailable;
        use OutputDensityUnavailableReason::NoVerifiedEdid;
        let output = DensityOutputTarget::from_outputs(&density_output_fixture()).unwrap();
        assert_eq!(output.readback(&output, None, 1), Unavailable(NoVerifiedEdid));
        for millimeters in [(0, 154), (87, 0), (160, 62), (1000, 1778), (41, 72)] {
            let sample = DrmDensityRead { millimeters, ..density_drm_fixture() };
            assert_eq!(output.readback(&output, Some(sample), 1), Unavailable(NoVerifiedEdid));
        }
    }

    #[test]
    fn m33j_density_rejects_replug_transform_and_native_mode_mismatch() {
        use CurrentOutputDensityReadback::Unavailable;
        use OutputDensityUnavailableReason::{AmbiguousTopology, IdentityOrViewportMismatch};
        let original = density_output_fixture();
        let before = DensityOutputTarget::from_outputs(&original).unwrap();
        for (key, value) in [
            ("id", serde_json::json!(16)),
            ("name", serde_json::json!("DSI-2")),
            ("transform", serde_json::json!("flipped-90")),
            ("current_mode", serde_json::json!({"width": 1080, "height": 1920, "refresh": 60000})),
        ] {
            let mut changed = original.clone();
            changed[0][key] = value;
            let after = DensityOutputTarget::from_outputs(&changed).unwrap();
            assert_eq!(before.readback(&after, Some(density_drm_fixture()), 9),
                Unavailable(IdentityOrViewportMismatch), "{key}");
        }
        let no_identity = serde_json::json!([{
            "name": "DSI-1", "active": true, "power": true,
            "transform": "90", "current_mode": {"width": 1080, "height": 1920, "refresh": 120000}
        }]);
        assert_eq!(DensityOutputTarget::from_outputs(&no_identity), Err(IdentityOrViewportMismatch));
        let mut duplicate = original.clone();
        let mut other = original[0].clone();
        other["active"] = false.into();
        duplicate.as_array_mut().unwrap().push(other);
        assert_eq!(DensityOutputTarget::from_outputs(&duplicate), Err(AmbiguousTopology));
        let multicard = serde_json::json!([original[0], {
            "id": 20, "name": "HDMI-A-1", "active": true, "power": true,
            "transform": "normal", "current_mode": {"width": 1920, "height": 1080, "refresh": 60000}
        }]);
        assert_eq!(DensityOutputTarget::from_outputs(&multicard), Err(AmbiguousTopology));
        let off = serde_json::json!([{
            "id": 15, "name": "DSI-1", "active": true, "power": false,
            "transform": "90", "current_mode": {"width": 1080, "height": 1920, "refresh": 120000}
        }]);
        assert_eq!(DensityOutputTarget::from_outputs(&off), Err(AmbiguousTopology));
        for mode in [(1920, 1080, 120000), (1080, 1920, 119984), (1080, 1920, 60000)] {
            let mismatched = DrmDensityRead { mode, ..density_drm_fixture() };
            assert_eq!(before.readback(&before, Some(mismatched), 9),
                Unavailable(IdentityOrViewportMismatch));
        }
        assert_eq!(before.readback(&before, Some(density_drm_fixture()), 0),
            Unavailable(IdentityOrViewportMismatch));
    }


    #[test]
    fn parses_wpctl_and_pactl_volumes() {
        assert_eq!(parse_wpctl_volume("Volume: 0.65\n"), Some((65, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.25\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("bad"), None);

        let pactl = "Volume: front-left: 45875 /  70% / -9.30 dB,   front-right: 45875 /  70% / -9.30 dB";
        assert_eq!(parse_pactl_volume(pactl), Some(70));
        assert_eq!(parse_pactl_volume("Volume: 150%"), Some(100));
    }

    #[test]
    fn parses_battery_and_scales_brightness() {
        assert_eq!(parse_battery_reading("84\n", "Discharging\n"), Some((84, false)));
        assert_eq!(parse_battery_reading("100", "Full"), Some((100, true)));
        assert_eq!(parse_battery_reading("9", "Not charging"), Some((9, false)));
        assert_eq!(parse_battery_reading("255", "Charging"), None);
        assert_eq!(parse_battery_reading("42", "Charging"), Some((42, true)));
        assert_eq!(parse_battery_reading("nope", "Charging"), None);

        assert_eq!(scale_brightness_percent(500, 1000), 50);
        assert_eq!(scale_brightness_percent(0, 1000), 0);
        assert_eq!(scale_brightness_percent(1200, 1000), 100);
        assert_eq!(scale_brightness_percent(10, 0), 100);
    }

    #[test]
    fn parse_battery_reading_handles_full_charging_discharging_and_sysfs_whitespace() {
        // Plugged-in Full (any case / sysfs trailing newline or whitespace) maps to green charging state.
        assert_eq!(parse_battery_reading("100\n", "Full\n"), Some((100, true)));
        assert_eq!(parse_battery_reading(" 100 \r\n", "  full \r\n"), Some((100, true)));
        assert_eq!(parse_battery_reading("99", "\tFULL\n"), Some((99, true)));

        // Actively Charging maps to green charging state across case/whitespace variants.
        assert_eq!(parse_battery_reading("0\n", "Charging\n"), Some((0, true)));
        assert_eq!(parse_battery_reading(" 58 ", "  cHaRgInG\r\n"), Some((58, true)));

        // Discharging, Not charging, Unknown, empty, and unrecognized strings stay non-charging.
        for status in [
            "Discharging",
            "discharging\n",
            "  DISCHARGING \r\n",
            "Not charging",
            "Not charging\n",
            "Stopped",
            "Unknown\n",
            "",
            "   \n",
            "Fully charged",
        ] {
            assert_eq!(
                parse_battery_reading("100\n", status),
                Some((100, false)),
                "unexpected charging flag for status {status:?}"
            );
        }

        // Invalid or out-of-range capacities return None regardless of status.
        for bad_cap in ["101", "255", "-1", "", "  \n", "nan"] {
            assert_eq!(parse_battery_reading(bad_cap, "Full\n"), None);
            assert_eq!(parse_battery_reading(bad_cap, "Charging\n"), None);
        }
    }

    #[test]
    fn local_clock_formats_hm_and_bounds_minute_wait() {
        let (hm, wait) = local_clock_hm();
        assert_eq!(hm.len(), 5);
        assert_eq!(&hm[2..3], ":");
        assert!((1..=60).contains(&wait));
    }

    #[test]
    fn detects_steam_deck_dmi_os_release_and_overrides() {
        // LCD (Jupiter) and OLED (Galileo) via DMI even in KDE Desktop Mode
        assert!(detect_steam_deck_from(None, Some("Valve\n"), Some("Jupiter\n"), None, None, false, None));
        assert!(detect_steam_deck_from(None, Some("Valve"), None, Some("Galileo"), None, false, None));
        assert!(detect_steam_deck_from(None, Some("Valve"), None, None, Some("Steam Deck"), false, None));
        // Non-Valve vendor does not match Jupiter
        assert!(!detect_steam_deck_from(None, Some("ASUS"), Some("Jupiter"), None, None, false, None));
        // Gamescope session & SteamOS os-release
        assert!(detect_steam_deck_from(None, None, None, None, None, true, None));
        assert!(detect_steam_deck_from(None, None, None, None, None, false, Some("NAME=\"SteamOS\"\nID=steamos\n")));
        assert!(detect_steam_deck_from(None, None, None, None, None, false, Some("ID=bazzite\nVARIANT_ID=\"steamdeck\"\n")));
        assert!(!detect_steam_deck_from(None, Some("LENOVO"), Some("ThinkPad"), None, None, false, Some("ID=arch\n")));
        // Explicit env overrides win over hardware/session
        assert!(!detect_steam_deck_from(Some(false), Some("Valve"), Some("Jupiter"), None, None, true, Some("ID=steamos")));
        assert!(detect_steam_deck_from(Some(true), Some("LENOVO"), Some("ThinkPad"), None, None, false, None));
    }

    #[test]
    fn parses_linux_touchscreen_bitmasks() {
        // Direct multi-touch touchscreen: INPUT_PROP_DIRECT (bit 1 = 0x2), EV_ABS (bit 3 = 0x8), ABS_MT_POSITION_X (bit 53 = 0x20000000000000)
        assert!(parse_input_has_touchscreen("2", "b", "20000000000000", "0", 64));
        // Indirect touchpad (no INPUT_PROP_DIRECT)
        assert!(!parse_input_has_touchscreen("1", "b", "20000000000000", "0", 64));
        // Pen-only graphics tablet without MT (BTN_TOUCH = 330, BTN_TOOL_PEN = 320 -> word 5 = 0x401)
        assert!(!parse_input_has_touchscreen("2", "b", "3", "401 0 0 0 0 0", 64));
        // Single-touch direct screen without pen (BTN_TOUCH = 330 -> word 5 = 0x400)
        assert!(parse_input_has_touchscreen("2", "b", "3", "400 0 0 0 0 0", 64));
    }

    #[test]
    fn parses_steam_deck_edid_ppi() {
        let mut edid = [0u8; 128];
        edid[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // Steam Deck LCD panel: 800x1280 portrait, 94mm x 151mm (~215.5 PPI)
        edid[54] = 1; // non-zero pixel clock
        let (pw, ph, mw, mh): (u16, u16, u16, u16) = (800, 1280, 94, 151);
        edid[56] = (pw & 0xFF) as u8;
        edid[58] = ((pw >> 4) & 0xF0) as u8;
        edid[59] = (ph & 0xFF) as u8;
        edid[61] = ((ph >> 4) & 0xF0) as u8;
        edid[66] = (mw & 0xFF) as u8;
        edid[67] = (mh & 0xFF) as u8;
        edid[68] = (((mw >> 4) & 0xF0) | ((mh >> 8) & 0x0F)) as u8;
        let ppi = parse_edid_ppi(&edid).expect("valid Deck EDID");
        assert!((214.0..=217.0).contains(&ppi), "unexpected ppi {ppi}");

        // Invalid header rejected
        edid[0] = 0xFF;
        assert!(parse_edid_ppi(&edid).is_none());
    }

    #[test]
    fn s01_volume_and_brightness_clamping_and_malformed_input_fallbacks() {
        // Malformed / non-finite / negative wpctl readings fall back cleanly to None.
        assert_eq!(parse_wpctl_volume("Volume: NaN\n"), None);
        assert_eq!(parse_wpctl_volume("Volume: inf\n"), None);
        assert_eq!(parse_wpctl_volume("Volume: -0.25\n"), None);
        assert_eq!(parse_wpctl_volume(""), None);
        // Valid readings clamp to 0..=100 and preserve mute.
        assert_eq!(parse_wpctl_volume("Volume: 0.00"), Some((0, false)));
        assert_eq!(parse_wpctl_volume("Volume: 1.85 [MUTED]"), Some((100, true)));

        // pactl parsing clamps to 0..=100 and rejects missing percentages.
        assert_eq!(parse_pactl_volume("Volume: front-left: 0 / 0%"), Some(0));
        assert_eq!(parse_pactl_volume("Volume: front-left: 99999 / 250%"), Some(100));
        assert_eq!(parse_pactl_volume("Volume: invalid"), None);
        assert_eq!(parse_pactl_volume(""), None);

        // Brightness scaling is overflow-safe and handles zero/extreme max values.
        assert_eq!(scale_brightness_percent(0, 100), 0);
        assert_eq!(scale_brightness_percent(u64::MAX, u64::MAX), 100);
        assert_eq!(scale_brightness_percent(u64::MAX / 2, u64::MAX), 50);
        assert_eq!(scale_brightness_percent(0, 0), 100);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn s01_legacy_monitor_clamps_volume_and_enforces_brightness_min_floor() {
        let mut monitor = SystemMonitor::default();
        // Brightness never goes below the 5% safe floor or above 100%.
        monitor.set_brightness(0, None);
        assert_eq!(monitor.brightness_percent, Some(5));
        monitor.set_brightness(4, None);
        assert_eq!(monitor.brightness_percent, Some(5));
        monitor.set_brightness(42, None);
        assert_eq!(monitor.brightness_percent, Some(42));
        monitor.set_brightness(255, None);
        assert_eq!(monitor.brightness_percent, Some(100));

        // Volume clamps cleanly to 0..=100 and mute toggles without panicking.
        monitor.set_volume(200, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(100));
        assert!(!monitor.audio.lock().unwrap().volume_muted);
        monitor.toggle_mute(None);
        assert!(monitor.audio.lock().unwrap().volume_muted);
        monitor.set_volume(0, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(0));
        assert!(monitor.audio.lock().unwrap().volume_muted);
        monitor.set_volume(30, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(30));
        assert!(!monitor.audio.lock().unwrap().volume_muted);
    }

    #[test]
    fn audio_sink_classifier_localizes_the_label_not_the_hardware_name() {
        use i18n::Lang::*;
        for (lang, bluetooth, usb, phones, dummy, fallback) in [
            (Spanish, "Audio Bluetooth", "Audio USB", "Auriculares", "Salida virtual", "Salida de audio"),
            (French, "Audio Bluetooth", "Audio USB", "Casque", "Sortie virtuelle", "Sortie audio"),
            (Russian, "Аудио по Bluetooth", "USB-аудио", "Наушники", "Виртуальный выход", "Аудиовыход"),
        ] {
            let label = |node| friendly_audio_sink_name_for_lang(None, node, lang);
            assert_eq!(label("bluez_output.test"), bluetooth);
            assert_eq!(label("alsa_output.usb-DAC"), usb);
            assert_eq!(label("alsa_output.headphones"), phones);
            assert_eq!(label("auto_null"), dummy);
            assert_eq!(label(""), fallback);
            assert_eq!(friendly_audio_sink_name_for_lang(Some("Studio DAC"), "usb", lang), "Studio DAC");
        }
    }

    #[test]
    fn s01_friendly_audio_sink_naming_maps_raw_pipewire_alsa_and_fallbacks() {
        let zh = i18n::Lang::SimplifiedChinese;
        let en = i18n::Lang::English;

        // Raw ALSA/PipeWire UCM node names map to concise Chinese/English labels.
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Speaker__sink", zh),
            "内置扬声器"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Speaker__sink", en),
            "Built-in Speakers"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(
                Some("alsa_output.platform-sound.HiFi__Headphones__sink"),
                "alsa_output.platform-sound.HiFi__Headphones__sink",
                zh
            ),
            "耳机"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Headphones__sink", en),
            "Headphones"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.pci-0000_04_00.1.hdmi-stereo", zh),
            "HDMI / DisplayPort"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__DP__sink", en),
            "HDMI / DisplayPort"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "bluez_output.AA_BB_CC_DD_EE_FF.1", zh),
            "蓝牙音频"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "bluez_output.AA_BB_CC_DD_EE_FF.1", en),
            "Bluetooth Audio"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.usb-Generic_DAC_00-00.analog-stereo", zh),
            "USB 音频"
        );

        // Descriptive custom hardware names are preserved (with control/bidi chars stripped).
        assert_eq!(
            friendly_audio_sink_name_for_lang(
                Some("Sony WH-1000XM5\u{202e}\n"),
                "bluez_output.AA_BB_CC_DD_EE_FF.1",
                zh
            ),
            "Sony WH-1000XM5"
        );

        // Clean fallbacks for unrecognized or empty node names.
        assert_eq!(friendly_audio_sink_name_for_lang(None, "alsa_output.custom_dac_sink", en), "custom dac");
        assert_eq!(friendly_audio_sink_name_for_lang(None, "", zh), "音频输出");
        assert_eq!(friendly_audio_sink_name_for_lang(None, "", en), "Audio Output");
    }

    #[test]
    fn exact_volume_roundtrips_all_levels_after_backend_zero_or_unknown() {
        for original in 1..=100 {
            for while_muted in [None, Some(0)] {
                let (mut level, mut muted, mut prior) = (Some(original), false, None);
                assert_eq!(apply_mute_toggle(&mut level, &mut muted, &mut prior), (true, None));
                level = while_muted;
                assert_eq!(apply_mute_toggle(&mut level, &mut muted, &mut prior), (false, Some(original)));
                assert_eq!(level, Some(original));
                assert!(!muted);
            }
        }
    }

    #[test]
    fn s01_mute_unmute_preserves_exact_prior_volume_percentage() {
        let mut vol = Some(67u8);
        let mut muted = false;
        let mut prior = None;

        // Mute preserves 67% and records it as prior.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (true, None));
        assert!(muted);
        assert_eq!(vol, Some(67));
        assert_eq!(prior, Some(67));

        // Unmute keeps exact 67%.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (false, None));
        assert!(!muted);
        assert_eq!(vol, Some(67));

        // If backend reports 0% while muted, unmuting restores the exact prior 67%.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (true, None));
        vol = Some(0);
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (false, Some(67)));
        assert!(!muted);
        assert_eq!(vol, Some(67));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn s01_monitor_toggle_mute_preserves_and_restores_exact_prior_volume() {
        let mut monitor = SystemMonitor::default();
        monitor.set_volume(73, None);
        monitor.toggle_mute(None);
        {
            let audio = monitor.audio.lock().unwrap();
            assert!(audio.volume_muted);
            assert_eq!(audio.volume_percent, Some(73));
            assert_eq!(audio.pre_mute_volume, Some(73));
        }
        // Simulate a backend reporting 0% while muted; unmute must restore exact 73%.
        monitor.audio.lock().unwrap().volume_percent = Some(0);
        monitor.toggle_mute(None);
        {
            let audio = monitor.audio.lock().unwrap();
            assert!(!audio.volume_muted);
            assert_eq!(audio.volume_percent, Some(73));
        }
    }

    #[test]
    fn mic_source_parsers_handle_wpctl_pactl_muted_clamped_and_unavailable() {
        assert_eq!(parse_wpctl_volume("Volume: 0.64\n"), Some((64, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.64 [MUTED]\n"), Some((64, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.35\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("Node not found\n"), None);

        assert_eq!(
            parse_pactl_volume("Volume: mono: 52429 /  80% / -5.81 dB\n"),
            Some(80)
        );
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 98304 / 150% / 10.57 dB\n"),
            Some(100)
        );
        assert_eq!(parse_pactl_volume("Connection failure: Connection refused\n"), None);

        assert_eq!(parse_pactl_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_mute("Mute: no\n"), Some(false));
        assert_eq!(parse_pactl_mute("Mute: maybe\n"), None);
        assert_eq!(parse_pactl_mute(""), None);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn default_system_status_has_no_fabricated_mic_level() {
        let mut monitor = SystemMonitor::default();
        let status = monitor.snapshot(false, None);
        assert_eq!(status.mic_volume_percent, None);
        assert!(!status.mic_muted);
        assert!(!status.can_set_mic);
    }

    #[test]
    fn m29i_touchscreen_inventory_separates_positive_absent_empty_denied_unreadable_and_override() {
        use std::io::ErrorKind;

        // Direct multi-touch and single-touch devices classify as positive evidence.
        assert_eq!(
            classify_input_device_files(Ok("2"), Ok("b"), Ok("20000000000000"), Ok("0"), 64),
            InputDeviceTouchProbe::DirectTouchscreen
        );
        assert_eq!(
            classify_input_device_files(Ok("2"), Ok("b"), Ok("3"), Ok("400 0 0 0 0 0"), 64),
            InputDeviceTouchProbe::DirectTouchscreen
        );
        // Indirect touchpad and pen-only direct tablet are definitively not touchscreens.
        assert_eq!(
            classify_input_device_files(Ok("1"), Ok("b"), Ok("20000000000000"), Ok("0"), 64),
            InputDeviceTouchProbe::NotTouchscreen
        );
        assert_eq!(
            classify_input_device_files(Ok("2"), Ok("b"), Ok("3"), Ok("401 0 0 0 0 0"), 64),
            InputDeviceTouchProbe::NotTouchscreen
        );
        // Permission denials, missing capability files, and malformed hex never collapse to NotTouchscreen.
        assert_eq!(
            classify_input_device_files(Err(ErrorKind::PermissionDenied), Ok("b"), Ok("0"), Ok("0"), 64),
            InputDeviceTouchProbe::PermissionDenied
        );
        assert_eq!(
            classify_input_device_files(Ok("2"), Err(ErrorKind::PermissionDenied), Ok("0"), Ok("0"), 64),
            InputDeviceTouchProbe::PermissionDenied
        );
        assert_eq!(
            classify_input_device_files(Ok("2"), Ok("b"), Err(ErrorKind::PermissionDenied), Ok("0"), 64),
            InputDeviceTouchProbe::PermissionDenied
        );
        assert_eq!(
            classify_input_device_files(Ok("2"), Ok("b"), Ok("0"), Err(ErrorKind::NotFound), 64),
            InputDeviceTouchProbe::UnreadableCapabilities
        );
        assert_eq!(
            classify_input_device_files(Ok(""), Ok("b"), Ok("0"), Ok("0"), 64),
            InputDeviceTouchProbe::UnreadableCapabilities
        );
        assert_eq!(
            classify_input_device_files(Ok("not-hex"), Ok("b"), Ok("0"), Ok("0"), 64),
            InputDeviceTouchProbe::UnreadableCapabilities
        );

        // Inventory aggregation distinguishes empty/denied/unreadable vs confirmed absent.
        let empty = classify_touchscreen_inventory(None, false, Ok(&[]));
        assert_eq!(empty, TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::EmptyInventory));
        assert!(!empty.is_detected() && empty.is_unavailable() && !empty.is_confirmed_absent());

        let denied_dir = classify_touchscreen_inventory(None, false, Err(ErrorKind::PermissionDenied));
        assert_eq!(denied_dir, TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::PermissionDenied));
        assert!(!denied_dir.is_detected() && !denied_dir.is_confirmed_absent());

        let missing_dir = classify_touchscreen_inventory(None, false, Err(ErrorKind::NotFound));
        assert_eq!(missing_dir, TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::NoProvider));

        let mixed_denied = classify_touchscreen_inventory(
            None,
            false,
            Ok(&[InputDeviceTouchProbe::NotTouchscreen, InputDeviceTouchProbe::PermissionDenied]),
        );
        assert_eq!(mixed_denied, TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::PermissionDenied));

        let mixed_unreadable = classify_touchscreen_inventory(
            None,
            false,
            Ok(&[InputDeviceTouchProbe::NotTouchscreen, InputDeviceTouchProbe::UnreadableCapabilities]),
        );
        assert_eq!(
            mixed_unreadable,
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::UnreadableCapabilities)
        );

        // Positive direct device wins over an unrelated denied device.
        let positive_wins = classify_touchscreen_inventory(
            None,
            false,
            Ok(&[InputDeviceTouchProbe::PermissionDenied, InputDeviceTouchProbe::DirectTouchscreen]),
        );
        assert_eq!(positive_wins, TouchscreenReadback::Detected(TouchscreenSource::SysfsInput));
        assert!(positive_wins.is_detected() && positive_wins.has_positive_evidence());

        // Only readable non-empty inventory with zero touch devices is confirmed absent.
        let absent = classify_touchscreen_inventory(
            None,
            false,
            Ok(&[InputDeviceTouchProbe::NotTouchscreen, InputDeviceTouchProbe::NotTouchscreen]),
        );
        assert_eq!(absent, TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::SysfsInput));
        assert!(!absent.is_detected() && absent.is_confirmed_absent());

        // Explicit env overrides and Steam Deck profile fallback preserve login boolean behavior with provenance.
        assert_eq!(
            classify_touchscreen_inventory(Some(true), false, Err(ErrorKind::PermissionDenied)),
            TouchscreenReadback::Detected(TouchscreenSource::EnvOverride)
        );
        assert_eq!(
            classify_touchscreen_inventory(Some(false), true, Ok(&[InputDeviceTouchProbe::DirectTouchscreen])),
            TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::EnvOverride)
        );
        let deck_fallback = classify_touchscreen_inventory(None, true, Err(ErrorKind::PermissionDenied));
        assert_eq!(deck_fallback, TouchscreenReadback::Detected(TouchscreenSource::SteamDeckProfile));
        assert!(deck_fallback.is_detected() && !deck_fallback.has_positive_evidence());
    }

    #[test]
    fn m29i_touchscreen_resolve_handles_delayed_probe_disabled_and_runtime_touch_latch() {
        // Delayed startup before async HARDWARE finishes is Pending (boolean false, not confirmed absent).
        let pending = resolve_touchscreen_readback(None, false, false);
        assert_eq!(pending, TouchscreenReadback::Pending);
        assert!(pending.is_pending() && !pending.is_detected() && !pending.is_confirmed_absent());

        // Disabled probe (e.g. demo/isolated probe or failed thread spawn) is Unavailable(ProbeDisabled).
        let disabled = resolve_touchscreen_readback(None, false, true);
        assert_eq!(disabled, TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::ProbeDisabled));
        assert!(disabled.is_unavailable() && !disabled.is_detected());

        // Real observed runtime touch input latches positive across pending, denied, empty, and absent probes.
        for (probe, probe_disabled) in [
            (None, false),
            (None, true),
            (Some(TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::PermissionDenied)), false),
            (Some(TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::EmptyInventory)), false),
            (Some(TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::NoProvider)), false),
            (Some(TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::SysfsInput)), false),
            (Some(TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::EnvOverride)), false),
        ] {
            let latched = resolve_touchscreen_readback(probe, true, probe_disabled);
            assert_eq!(latched, TouchscreenReadback::Detected(TouchscreenSource::RuntimeTouch));
            assert!(latched.is_detected() && latched.has_positive_evidence());
        }
    }

    #[test]
    fn m29i_touchscreen_dir_probe_reads_synthetic_sysfs_tree() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "aurora-m29i-touch-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let root = TempDir(std::env::temp_dir().join(unique));
        std::fs::create_dir_all(&root.0).expect("create synthetic input root");

        // Nonexistent path -> NoProvider.
        assert_eq!(
            detect_touchscreen_readback_in_dir(&root.0.join("missing"), None, false, 64),
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::NoProvider)
        );

        // Empty inventory (ignoring non-inputN nodes such as mice/event0) -> EmptyInventory.
        std::fs::create_dir_all(root.0.join("event0")).expect("create event0");
        std::fs::write(root.0.join("mice"), "").expect("create mice");
        assert_eq!(
            detect_touchscreen_readback_in_dir(&root.0, None, false, 64),
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::EmptyInventory)
        );

        // input0 with missing capabilities/ev -> UnreadableCapabilities (not confirmed absent).
        let input0 = root.0.join("input0");
        std::fs::create_dir_all(input0.join("capabilities")).expect("create input0");
        std::fs::write(input0.join("properties"), "0\n").expect("write input0 properties");
        assert_eq!(
            detect_touchscreen_readback_in_dir(&root.0, None, false, 64),
            TouchscreenReadback::Unavailable(TouchscreenUnavailableReason::UnreadableCapabilities)
        );

        // Complete readable keyboard (input0) + pen-only tablet (input1) -> ConfirmedAbsent.
        std::fs::write(input0.join("capabilities/ev"), "120013\n").expect("write input0 ev");
        let input1 = root.0.join("input1");
        std::fs::create_dir_all(input1.join("capabilities")).expect("create input1");
        std::fs::write(input1.join("properties"), "2\n").expect("write input1 properties");
        std::fs::write(input1.join("capabilities/ev"), "b\n").expect("write input1 ev");
        std::fs::write(input1.join("capabilities/abs"), "3\n").expect("write input1 abs");
        std::fs::write(input1.join("capabilities/key"), "401 0 0 0 0 0\n").expect("write input1 key");
        assert_eq!(
            detect_touchscreen_readback_in_dir(&root.0, None, false, 64),
            TouchscreenReadback::ConfirmedAbsent(TouchscreenAbsentSource::SysfsInput)
        );

        // Adding input2 direct multi-touch touchscreen -> Detected(SysfsInput).
        let input2 = root.0.join("input2");
        std::fs::create_dir_all(input2.join("capabilities")).expect("create input2");
        std::fs::write(input2.join("properties"), "2\n").expect("write input2 properties");
        std::fs::write(input2.join("capabilities/ev"), "b\n").expect("write input2 ev");
        std::fs::write(input2.join("capabilities/abs"), "20000000000000\n").expect("write input2 abs");
        std::fs::write(input2.join("capabilities/key"), "0\n").expect("write input2 key");
        assert_eq!(
            detect_touchscreen_readback_in_dir(&root.0, None, false, 64),
            TouchscreenReadback::Detected(TouchscreenSource::SysfsInput)
        );
    }
}
