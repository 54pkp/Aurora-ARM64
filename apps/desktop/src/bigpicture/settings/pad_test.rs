//! The controller tester consumes only launcher navigation. It never grabs a
//! controller, restarts SDL or modifies input settings. Device identity lives
//! for this single inspection, not in saved preferences.
mod display;
#[cfg(test)]
mod tests;

use super::{Act, BigPicture, CONTROLLER, Page, Row, current_controller_panel, choice, menu_step, step_act};
use crate::bigpicture::{Playback, input::Press};
use super::pad_details::{addressable, controller_label, is_sysfs};
use client::pads::emulation::EmulatedDevice;
use client::pads::gyro::{
    CalibrationSampleOutcome, CalibrationState, GyroBias, GyroBehavior, GyroCalibrator,
    check_controller_imu,
};
use client::{DetectedController, DetectionSnapshot, LiveInput, PadCalibration};
use egui::{Context, Id, Ui};
use i18n::t;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ui::{Theme, icons};

const GYRO_BIAS_FILENAME: &str = "gyro_bias.json";

fn gyro_bias_path() -> PathBuf {
    client::store::config_dir().join(GYRO_BIAS_FILENAME)
}

fn load_gyro_bias_from_path(path: &Path) -> GyroBias {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return GyroBias::default();
    };
    if !meta.file_type().is_file() || meta.len() > 16 * 1024 {
        return GyroBias::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<GyroBias>(&raw).ok())
        .map(GyroBias::sanitized)
        .unwrap_or_default()
}

fn save_gyro_bias_to_path(path: &Path, bias: GyroBias) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(&bias.sanitized())
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(json.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|err| err.error)
}

fn load_gyro_bias() -> GyroBias {
    load_gyro_bias_from_path(&gyro_bias_path())
}

fn save_gyro_bias(bias: GyroBias) -> std::io::Result<()> {
    let sanitized = bias.sanitized();
    save_gyro_bias_to_path(&gyro_bias_path(), sanitized)?;
    client::pads::reload_gyro_bias(sanitized);
    Ok(())
}

fn configured_global_target() -> Option<EmulatedDevice> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some(super::game_input::effective_global_target())
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        None
    }
}

fn active_target_metadata(
    pads: &[&DetectedController],
    configured_global: Option<EmulatedDevice>,
) -> Option<Vec<String>> {
    if let Some(dev) = configured_global
        && !dev.is_motion_capable()
    {
        return Some(vec![dev.inputplumber_target_id().to_owned()]);
    }
    let mut targets = Vec::new();
    if let Some(dev) = configured_global {
        targets.push(dev.inputplumber_target_id().to_owned());
    }
    for pad in pads {
        if let Some(dev) = infer_virtual_target(pad) {
            let id = dev.inputplumber_target_id();
            if !targets.iter().any(|existing| existing == id) {
                targets.push(id.to_owned());
            }
        }
    }
    (!targets.is_empty()).then_some(targets)
}

fn select_gyro_pad<'a>(
    pads: &[&'a DetectedController],
    configured_global: Option<EmulatedDevice>,
) -> Option<&'a DetectedController> {
    if let Some(imu_pad) = pads.iter().copied().find(|pad| check_controller_imu(pad).is_ok()) {
        return Some(imu_pad);
    }
    if let Some(global) = configured_global
        && let Some(matched) = pads
            .iter()
            .copied()
            .find(|pad| infer_virtual_target(pad) == Some(global))
    {
        return Some(matched);
    }
    if let Some(motion_pad) = pads
        .iter()
        .copied()
        .find(|pad| infer_virtual_target(pad).is_some_and(EmulatedDevice::is_motion_capable))
    {
        return Some(motion_pad);
    }
    pads.first().copied()
}

fn zh(en: &'static str, zh_cn: &'static str) -> &'static str {
    if i18n::language() == i18n::Lang::SimplifiedChinese { zh_cn } else { en }
}

const GYRO_BEHAVIORS: [GyroBehavior; 5] = [
    GyroBehavior::Off,
    GyroBehavior::AsRightStick,
    GyroBehavior::AsLeftStick,
    GyroBehavior::AsMouse,
    GyroBehavior::AsDpad,
];

fn gyro_behavior_label(behavior: GyroBehavior) -> &'static str {
    match behavior {
        GyroBehavior::Off => zh("Off", "关闭"),
        GyroBehavior::AsRightStick => zh("As Right Stick", "映射为右摇杆"),
        GyroBehavior::AsLeftStick => zh("As Left Stick", "映射为左摇杆"),
        GyroBehavior::AsMouse => zh("As Mouse", "映射为鼠标"),
        GyroBehavior::AsDpad => zh("As D-Pad", "映射为方向键"),
    }
}

/// Target-aware gyro calibration availability gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GyroCalibrationGate {
    /// Active controller and virtual target support native IMU/gyro input.
    Ready,
    /// Active virtual controller target (`xb360` / `xbox-series`) lacks native gyro.
    NoTargetMotion { target: EmulatedDevice },
    /// Controller hardware or driver reports no IMU sensor.
    NoHardwareImu,
}

fn infer_virtual_target(pad: &DetectedController) -> Option<EmulatedDevice> {
    match (pad.vendor_id, pad.product_id) {
        (0x28de, 0x1205) => return Some(EmulatedDevice::DeckUhid),
        (0x045e, 0x0b12) => return Some(EmulatedDevice::XboxSeries),
        (0x045e, 0x028e) => return Some(EmulatedDevice::Xbox360),
        (0x054c, 0x0ce6) => return Some(EmulatedDevice::DualSense),
        _ => {}
    }
    let lower = pad.name.to_ascii_lowercase();
    if lower.contains("xbox series") || lower.contains("xbox-series") {
        Some(EmulatedDevice::XboxSeries)
    } else if lower.contains("xbox 360") || lower.contains("x-box 360") || lower.contains("xb360") {
        Some(EmulatedDevice::Xbox360)
    } else if lower.contains("dualsense") {
        Some(EmulatedDevice::DualSense)
    } else if lower.contains("steam deck") || lower.contains("neptune") {
        Some(EmulatedDevice::DeckUhid)
    } else {
        None
    }
}

/// Gate gyro calibration by real Odin 3 InputPlumber target motion capability
/// (`deck-uhid` / `ds5` = motion-capable; `xb360` / `xbox-series` = no native gyro)
/// and live controller IMU presence via [`check_controller_imu`].
pub(super) fn gyro_calibration_gate(
    pad: &DetectedController,
    active_targets: Option<&[String]>,
) -> GyroCalibrationGate {
    if let Some(targets) = active_targets {
        let mut non_motion_target = None;
        let mut has_motion_target = false;
        for raw in targets.iter().take(16) {
            if let Some(dev) = EmulatedDevice::from_target_id(raw) {
                if dev.is_motion_capable() {
                    has_motion_target = true;
                } else if non_motion_target.is_none() {
                    non_motion_target = Some(dev);
                }
            }
        }
        if !has_motion_target
            && let Some(target) = non_motion_target
        {
            return GyroCalibrationGate::NoTargetMotion { target };
        }
    }
    // A complementary Deck target may be present in the same composite,
    // but the selected xb360/xbox-series interface still has no native gyro.
    if let Some(target) = infer_virtual_target(pad)
        && !target.is_motion_capable()
    {
        return GyroCalibrationGate::NoTargetMotion { target };
    }
    if check_controller_imu(pad).is_ok() {
        GyroCalibrationGate::Ready
    } else {
        GyroCalibrationGate::NoHardwareImu
    }
}

pub(super) fn gyro_gate_warning(gate: GyroCalibrationGate) -> Option<String> {
    match gate {
        GyroCalibrationGate::Ready => None,
        GyroCalibrationGate::NoTargetMotion { target } => Some(if i18n::language() == i18n::Lang::SimplifiedChinese {
            format!(
                "警告：当前虚拟控制器目标 {} ({}) 不支持原生陀螺仪。请切换为 Steam Deck (deck-uhid) 或 DualSense (ds5) 后再校准。",
                target.label(),
                target.inputplumber_target_id()
            )
        } else {
            format!(
                "Warning: {} ({}) virtual target lacks native gyro. Switch to Steam Deck (deck-uhid) or DualSense (ds5) to calibrate.",
                target.label(),
                target.inputplumber_target_id()
            )
        }),
        GyroCalibrationGate::NoHardwareImu => Some(
            zh(
                "No IMU sensor detected on this controller; gyro calibration unavailable.",
                "当前控制器未检测到陀螺仪传感器，无法进行陀螺仪校准。",
            )
            .to_owned(),
        ),
    }
}

struct GyroUiState {
    behavior: GyroBehavior,
    calibrator: GyroCalibrator,
}

impl Default for GyroUiState {
    fn default() -> Self {
        Self {
            behavior: GyroBehavior::Off,
            calibrator: GyroCalibrator::with_prior_bias(false, load_gyro_bias()),
        }
    }
}

fn gyro_ui_state() -> &'static Mutex<GyroUiState> {
    static STATE: OnceLock<Mutex<GyroUiState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(GyroUiState::default()))
}

fn gyro_calibration_row(pad: &DetectedController, active_targets: Option<&[String]>) -> Row {
    let gate = gyro_calibration_gate(pad, active_targets);
    let label = zh("Gyro calibration", "陀螺仪校准");
    if let Some(warning) = gyro_gate_warning(gate) {
        if let Ok(mut st) = gyro_ui_state().lock() {
            st.calibrator.set_has_imu(false);
        }
        return choice(
            "ctrl-gyro-calibration",
            label,
            &warning,
            zh("Unavailable (No Gyro)", "不可用（无陀螺仪）").to_owned(),
            true,
            true,
            step_act(|_, _, _, _| {}),
        );
    }

    let (idx, value, note) = {
        let mut st = gyro_ui_state().lock().unwrap_or_else(|e| e.into_inner());
        st.calibrator.set_has_imu(true);
        let idx = GYRO_BEHAVIORS
            .iter()
            .position(|b| *b == st.behavior)
            .unwrap_or(0);
        let bias = st.calibrator.bias();
        let cal_status = match st.calibrator.state() {
            CalibrationState::Sampling { collected, target, .. } => {
                if i18n::language() == i18n::Lang::SimplifiedChinese {
                    format!("静止校准中 {collected}/{target}")
                } else {
                    format!("Calibrating {collected}/{target}")
                }
            }
            CalibrationState::Completed if bias.calibrated => {
                if i18n::language() == i18n::Lang::SimplifiedChinese {
                    format!(
                        "零偏已校准 ({:+.2}, {:+.2}, {:+.2}°/s)",
                        bias.offset_deg_s[0], bias.offset_deg_s[1], bias.offset_deg_s[2]
                    )
                } else {
                    format!(
                        "Zero-drift calibrated ({:+.2}, {:+.2}, {:+.2} deg/s)",
                        bias.offset_deg_s[0], bias.offset_deg_s[1], bias.offset_deg_s[2]
                    )
                }
            }
            _ => zh(
                "Left/Right switches gyro mode; open input test to sample stationary zero-drift bias.",
                "左右键切换陀螺仪模式；进入输入测试可执行静止零偏校准。",
            )
            .to_owned(),
        };
        (idx, gyro_behavior_label(st.behavior).to_owned(), cal_status)
    };

    choice(
        "ctrl-gyro-calibration",
        label,
        &note,
        value,
        idx == 0,
        idx + 1 >= GYRO_BEHAVIORS.len(),
        menu_step(GYRO_BEHAVIORS.iter().copied().map(gyro_behavior_label), Some(idx), |_, _, _, change| {
            let mut st = gyro_ui_state().lock().unwrap_or_else(|e| e.into_inner());
            let cur = GYRO_BEHAVIORS
                .iter()
                .position(|b| *b == st.behavior)
                .unwrap_or(0);
            let next = change.index(GYRO_BEHAVIORS.len(), cur);
            st.behavior = GYRO_BEHAVIORS[next];
            let mut cfg = client::controller_settings();
            cfg.calibration.gyro_enabled = st.behavior.is_enabled();
            client::set_controller_settings(cfg);
        }),
    )
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl super::SettingsState {
    // Reuse the settings page's cold snapshot + single delayed follow-up.
    // Do not start a second reader or interrupt an active test.
    pub(in crate::bigpicture) fn invalidate_pad_inventory(&mut self) {
        self.controller_cache = None;
    }
}

const HOLD: Duration = Duration::from_millis(750);
const QUIET: Duration = Duration::from_millis(140);

#[derive(Clone, PartialEq)]
struct Device {
    id: String,
    name: String,
    backend: &'static str,
    vendor: u16,
    product: u16,
    has_gyro: bool,
}

impl From<&DetectedController> for Device {
    fn from(pad: &DetectedController) -> Self {
        Self {
            id: pad.id.clone(),
            name: pad.name.clone(),
            backend: pad.backend,
            vendor: pad.vendor_id,
            product: pad.product_id,
            has_gyro: pad.has_gyro,
        }
    }
}

impl Device {
    fn available(&self, pads: &[DetectedController]) -> bool {
        pads.iter().any(|pad| self.matches(pad) && addressable(pads, pad))
    }

    /// The slot may change when a different controller disconnects.
    fn matches(&self, pad: &DetectedController) -> bool {
        !is_sysfs(pad.backend)
            && !self.id.trim().is_empty()
            && self.id == pad.id
            && self.backend == pad.backend
            && self.name == pad.name
            && self.vendor == pad.vendor_id
            && self.product == pad.product_id
    }
}

#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum MotionReason {
    /// Hardware or driver reports no motion sensor (or no virtual Xbox 360 target is active).
    #[default]
    HardwareUnavailable,
    /// InputPlumber exposes a virtual Xbox 360 gamepad target, which has no HID gyro/accelerometer report.
    VirtualXbox360 {
        /// Active InputPlumber gamepad target summary reported read-only (e.g. `"xb360"` or `"deck-uhid, xb360"`).
        target_profile: String,
    },
}

#[cfg(any(test, target_os = "linux"))]
fn is_xbox360_pad(pad: &Device) -> bool {
    if pad.vendor == 0x045e && pad.product == 0x028e {
        return true;
    }
    if pad.vendor == 0 && pad.product == 0 {
        let lower = pad.name.to_ascii_lowercase();
        return lower.contains("xbox 360") || lower.contains("x-box 360") || lower.contains("xb360");
    }
    false
}

#[cfg(any(test, target_os = "linux"))]
fn sanitize_target_token(raw: &str) -> String {
    raw.chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
                )
        })
        .skip_while(|ch| ch.is_whitespace())
        .take(32)
        .collect::<String>()
        .trim_end()
        .to_ascii_lowercase()
}

#[cfg(any(test, target_os = "linux"))]
fn is_xbox360_target_name(kind: &str) -> bool {
    let kind = sanitize_target_token(kind);
    matches!(kind.as_str(), "xb360" | "xbox-360" | "xbox360")
}

#[cfg(any(test, target_os = "linux"))]
fn classify_motion_reason(pad: &Device, active_targets: Option<&[String]>) -> MotionReason {
    if pad.has_gyro || is_sysfs(pad.backend) || !is_xbox360_pad(pad) {
        return MotionReason::HardwareUnavailable;
    }
    let Some(targets) = active_targets else {
        return MotionReason::HardwareUnavailable;
    };
    let clean_targets: Vec<String> = targets
        .iter()
        .take(16)
        .map(|s| sanitize_target_token(s))
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_targets.iter().any(|t| is_xbox360_target_name(t)) {
        return MotionReason::HardwareUnavailable;
    }
    let mut pads: Vec<String> = clean_targets
        .into_iter()
        .filter(|s| !matches!(s.as_str(), "keyboard" | "mouse" | "dbus" | "touchpad" | "touchscreen"))
        .collect();
    pads.sort_unstable();
    pads.dedup();
    let target_profile = if pads.is_empty() {
        "xb360".to_string()
    } else {
        pads.join(", ")
    };
    MotionReason::VirtualXbox360 { target_profile }
}

/// Read-only inspection of InputPlumber's active target device types on the system bus.
/// Never auto-starts InputPlumber, installs subscriptions, or mutates profiles/targets.
#[cfg(target_os = "linux")]
async fn read_inputplumber_targets() -> Option<Vec<String>> {
    use futures_util::future::try_join_all;
    use zbus::{
        Connection, Proxy,
        proxy::{CacheProperties, MethodFlags},
        zvariant::OwnedValue,
    };

    if !std::path::Path::new("/run/dbus/system_bus_socket").exists() {
        return None;
    }

    async fn get_prop(
        bus: &Connection,
        unique: &str,
        path: &str,
        iface: &str,
        key: &str,
    ) -> Result<OwnedValue, ()> {
        let p = zbus::proxy::Builder::<Proxy>::new(bus)
            .destination(unique)
            .map_err(|_| ())?
            .path(path)
            .map_err(|_| ())?
            .interface("org.freedesktop.DBus.Properties")
            .map_err(|_| ())?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(|_| ())?;
        p.call_with_flags::<_, _, OwnedValue>(
            "Get",
            MethodFlags::NoAutoStart.into(),
            &(iface, key),
        )
        .await
        .map_err(|_| ())?
        .ok_or(())
    }

    tokio::time::timeout(Duration::from_millis(500), async {
        let bus = Connection::system().await.ok()?;
        let dbus = zbus::proxy::Builder::<Proxy>::new(&bus)
            .destination("org.freedesktop.DBus")
            .ok()?
            .path("/org/freedesktop/DBus")
            .ok()?
            .interface("org.freedesktop.DBus")
            .ok()?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok()?;
        let unique = dbus
            .call_with_flags::<_, _, String>(
                "GetNameOwner",
                MethodFlags::NoAutoStart.into(),
                &("org.shadowblip.InputPlumber",),
            )
            .await
            .ok()??;
        if !unique.starts_with(':') {
            return None;
        }
        let paths_val = get_prop(
            &bus,
            &unique,
            "/org/shadowblip/InputPlumber/CompositeDevice0",
            "org.shadowblip.Input.CompositeDevice",
            "TargetDevices",
        )
        .await
        .ok()?;
        let paths = Vec::<String>::try_from(paths_val).ok()?;
        if paths.len() > 16
            || !paths.iter().enumerate().all(|(i, p)| !p.is_empty() && !paths[..i].contains(p))
        {
            return None;
        }
        let types = try_join_all(
            paths
                .iter()
                .map(|path| get_prop(&bus, &unique, path, "org.shadowblip.Input.Target", "DeviceType")),
        )
        .await
        .ok()?;
        types
            .into_iter()
            .map(|v| String::try_from(v).ok())
            .collect::<Option<Vec<String>>>()
    })
    .await
    .ok()
    .flatten()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Buttons(u32);

impl Buttons {
    const MISC: u32 = 1 << 16;
    const TOUCH: u32 = 1 << 17;
    fn from_live(live: &LiveInput) -> Self {
        let mut result = u32::from(live.raw_buttons) | ((live.misc as u32) << 16) | ((live.touchpad as u32) << 17);
        for (i, pressed) in live.paddles.iter().enumerate() {
            result |= (*pressed as u32) << (18 + i);
        }
        Self(result)
    }
}

fn rounded(v: f32, scale: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        let r = (v.clamp(min, max) * scale).round() / scale;
        if r == 0.0 { 0.0 } else { r }
    } else {
        0.0
    }
}

/// Match the displayed precision so sub-pixel jitter doesn't wake the UI.
fn visible(live: &LiveInput) -> LiveInput {
    let mut v = live.clone();
    for x in [
        &mut v.raw_lx,
        &mut v.raw_ly,
        &mut v.raw_rx,
        &mut v.raw_ry,
        &mut v.lx,
        &mut v.ly,
        &mut v.rx,
        &mut v.ry,
    ] {
        *x = rounded(*x, 100.0, -1.0, 1.0);
    }
    for x in [&mut v.raw_lt, &mut v.raw_rt, &mut v.lt, &mut v.rt] {
        *x = rounded(*x, 100.0, 0.0, 1.0);
    }
    for x in v.gyro.iter_mut().chain(&mut v.accel) {
        *x = rounded(*x, 10.0, -999.0, 999.0);
    }
    for x in &mut v.raw_gyro {
        *x = rounded(*x, 1000.0, -999.0, 999.0);
    }
    v
}

#[derive(Clone, Default, PartialEq)]
struct View {
    live: Option<LiveInput>,
    motion_capture: super::controller_wizard::MotionCapture,
    seen: Buttons,
    disconnected: bool,
    armed: Vec<Arc<Device>>,
    held: Option<(String, Instant)>,
    exit: bool,
    opening: Option<Buttons>,
    stale: bool,
    motion_reason: MotionReason,
    selected_back_only: bool,
}

impl View {
    fn ingest(&mut self, chosen: &Device, all: &DetectionSnapshot, swap: bool, now: Instant) -> bool {
        self.ingest_pads(chosen, &all.controllers, swap, now)
    }

    fn ingest_pads(&mut self, chosen: &Device, pads: &[DetectedController], swap: bool, now: Instant) -> bool {
        let previous = self.clone();
        let back = if swap { 0x1000 } else { 0x2000 };
        let chosen_id = chosen.id.trim();
        let match_count = if chosen_id.is_empty() {
            0
        } else {
            pads.iter()
                .filter(|p| !is_sysfs(p.backend) && p.id.trim() == chosen_id)
                .count()
        };
        if !self.disconnected
            && !chosen_id.is_empty()
            && match_count == 1
            && let Some(pad) = pads.iter().find(|p| chosen.matches(p) && addressable(pads, p))
        {
            let pressed = Buttons::from_live(&pad.live);
            // A held confirm or stuck button on entry must not mark that
            // control as tested or prevent checking other buttons.
            let pending = self.opening.get_or_insert(pressed);
            pending.0 &= pressed.0;
            self.seen.0 |= pressed.0 & !pending.0;
            self.motion_capture.publish(pad.live.has_motion.then_some(pad.live.raw_gyro));
            self.live = Some(visible(&pad.live));
            self.stale = false;
        } else if !chosen_id.is_empty()
            && match_count == 0
            && !self.stale
            && self.live.is_none()
            && !self.disconnected
        {
            // An inspection can start halfway through a host enumeration.
            // One empty publication at that boundary is inconclusive.
            self.stale = true;
        } else {
            // Reconnection requires a new explicit selection, even if a
            // recycled slot, device path or SDL instance ID looks familiar.
            self.disconnected = true;
            self.live = None;
            self.motion_capture.stop();
            self.seen = Buttons::default();
            self.opening = None;
            self.stale = false;
            self.motion_reason = MotionReason::HardwareUnavailable;
        }
        // Only a release on this connection authorizes its next Back hold.
        // Forget missing, ambiguous and chorded sources independently.
        let unique = |p: &DetectedController| addressable(pads, p);
        self.armed.retain(|device| {
            pads.iter().any(|p| {
                device.matches(p) && unique(p) && p.live.raw_buttons & (back | 0x0400) != (back | 0x0400)
            })
        });
        if self.live.is_some() || self.disconnected {
            for p in pads.iter().filter(|p| !self.selected_back_only || chosen.matches(p)) {
                if p.live.raw_buttons & back == 0 && unique(p) && !self.armed.iter().any(|d| d.matches(p)) {
                    self.armed.push(Arc::new(Device::from(p)));
                }
            }
        }
        let old = self.held.as_ref().map(|h| h.0.as_str());
        let down = pads
            .iter()
            // Guide + A/B is a chord, not a long press of back.
            .filter(|pad| pad.live.raw_buttons & (back | 0x0400) == back)
            .filter(|p| self.armed.iter().any(|d| d.matches(p)))
            .min_by_key(|pad| Some(pad.id.as_str()) != old);
        match down {
            Some(pad) => {
                if old != Some(pad.id.as_str()) {
                    self.held = Some((pad.id.clone(), now));
                }
                if self
                    .held
                    .as_ref()
                    .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= HOLD)
                {
                    self.exit = true;
                }
            }
            _ => self.held = None,
        }
        *self != previous
    }
}

pub(super) struct Test {
    pad: Device,
    shared: Arc<Mutex<View>>,
    _subscription: Option<Box<dyn Send + Sync>>,
    leaving: bool,
    quiet_since: Option<Instant>,
    calibration: PadCalibration,
    gyro_calibrator: GyroCalibrator,
    read_only: bool,
}

impl Test {
    fn begin(
        mut pad: Device,
        label: String,
        ctx: &Context,
        swap: bool,
        rt: &tokio::runtime::Handle,
        read_only: bool,
    ) -> Self {
        let shared = Arc::new(Mutex::new(View { selected_back_only: read_only, ..View::default() }));
        let data = shared.clone();
        let watch = pad.clone();
        // Match against the exact observed name. Only the display copy is sanitized.
        pad.name = label;
        let wake = ctx.clone();
        #[cfg(target_os = "linux")]
        if !watch.has_gyro && is_xbox360_pad(&watch) {
            let weak = Arc::downgrade(&shared);
            let probe_pad = watch.clone();
            let probe_wake = ctx.clone();
            rt.spawn(async move {
                let targets = read_inputplumber_targets().await;
                let reason = classify_motion_reason(&probe_pad, targets.as_deref());
                if let Some(view_lock) = weak.upgrade() {
                    let mut view = view_lock.lock().unwrap_or_else(|e| e.into_inner());
                    if !view.disconnected && view.motion_reason != reason {
                        view.motion_reason = reason;
                        drop(view);
                        probe_wake.request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = rt;
        let guard = DetectionSnapshot::inspect_inputs(move |next| {
            let changed = data
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ingest(&watch, next, swap, Instant::now());
            if changed {
                wake.request_repaint_after_for(Duration::from_millis(16), egui::ViewportId::ROOT);
            }
        });
        let has_gyro = pad.has_gyro;
        Self {
            pad,
            shared,
            _subscription: Some(Box::new(guard)),
            leaving: false,
            quiet_since: None,
            calibration: client::controller_settings().calibration.clamped(),
            gyro_calibrator: GyroCalibrator::with_prior_bias(
                has_gyro, if read_only { GyroBias::default() } else { load_gyro_bias() },
            ),
            read_only,
        }
    }

    fn quiet(&mut self, now: Instant, clear: bool) -> bool {
        if !self.leaving || !clear {
            self.quiet_since = None;
            return false;
        }
        let since = *self.quiet_since.get_or_insert(now);
        now.saturating_duration_since(since) >= QUIET
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl BigPicture {
    // A wake can overtake sleep without a blur or a new device count.
    // Drop the inspection subscription and its pre-sleep Back timer.
    pub(in crate::bigpicture) fn invalidate_pad_test(&mut self) {
        self.settings.invalidate_pad_inventory();
        if self.settings.input_test.take().is_some()
            && self.page() == Page::Settings
            && self.settings.section == CONTROLLER
        {
            focus_refresh(self);
        }
    }
}

fn focus_refresh(bp: &mut BigPicture) {
    let id = Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()));
    bp.focus.current = Some(id);
    bp.settings.last_focus = Some(id);
    bp.settings.rows_paused = None;
    bp.scroller("rows").target = 0.0;
}

pub(super) fn rows(bp: &BigPicture, devices: &DetectionSnapshot) -> Vec<Row> {
    rows_with_global_target(bp, devices, configured_global_target())
}

pub(super) use super::controller_wizard::TestOrigin;
#[cfg(test)]
use super::controller_calibration_active;

pub(super) struct TestRequest {
    pad: Device,
    display_name: String,
    row_id: Id,
    origin: TestOrigin,
}

impl TestRequest {
    pub(super) fn display_name(&self) -> &str {
        &self.display_name
    }
}

fn activate_with(
    bp: &mut BigPicture,
    request: TestRequest,
    current: impl FnOnce() -> DetectionSnapshot,
    begin: impl FnOnce(TestRequest) -> Test,
) -> bool {
    let from_calibration = request.origin != TestOrigin::ExistingRoot;
    if bp.playback != Playback::Idle || bp.in_game() || bp.settings.input_test.is_some()
        || bp.page() != Page::Settings || bp.settings.section != CONTROLLER
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.launch_dialog
        || !request.origin.allows_panel(current_controller_panel(bp))
    {
        return false;
    }
    // The cached visible row can outlive the actual connection. Use the same
    // exact latest-snapshot identity guard before opening the existing reader.
    let snapshot = current();
    if !request.pad.available(&snapshot.controllers) || (request.origin == TestOrigin::WizardGyro &&
        !wizard_gyro_device(&snapshot, configured_global_target()).is_ok_and(|p| request.pad.matches(p))) {
        bp.settings.controller_cache = None;
        focus_refresh(bp);
        return true;
    }
    let row_id = request.row_id;
    bp.settings.input_test = Some(begin(request));
    if from_calibration {
        bp.focus.current = Some(row_id);
        bp.settings.last_focus = Some(row_id);
    }
    true
}

pub(super) fn activate(
    bp: &mut BigPicture, request: TestRequest, ctx: &Context,
    swap: bool, rt: &tokio::runtime::Handle,
) {
    if activate_with(bp, request, client::poll_controllers, |request| {
        Test::begin(request.pad, request.display_name, ctx, swap, rt,
            request.origin.read_only())
    }) {
        ctx.request_repaint();
    }
}

pub(super) fn device_rows(
    bp: &BigPicture, devices: &DetectionSnapshot, origin: TestOrigin,
) -> Vec<Row> {
    if bp.in_game() || bp.playback != Playback::Idle {
        return vec![Row::Info {
            label: t!("Test Device Inputs").into(),
            value: t!("Available when no game is running").into(),
        }];
    }
    devices.controllers
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let display_name = controller_label(item);
            if !addressable(&devices.controllers, item) {
                return Row::Info {
                    label: display_name,
                    value: (if is_sysfs(item.backend) { t!("No permissions") } else { t!("Input unavailable") }).into(),
                };
            }
            let key = format!("ctrl-test-{}", item.id.trim());
            let request = TestRequest {
                pad: Device::from(item),
                display_name: display_name.clone(),
                row_id: Id::unique(("bp-set-row", CONTROLLER, key.as_str())),
                origin,
            };
            Row::Button {
                key,
                icon: icons::CONTROLLER,
                label: t!(
                    "Test input · {number} · {controller}",
                    number = index + 1,
                    controller = &display_name
                ),
                checked: false,
                danger: false,
                act: Act::TestController(request),
            }
        })
        .collect()
}

fn wizard_gyro_device(devices: &DetectionSnapshot, global: Option<EmulatedDevice>) -> Result<&DetectedController, String> {
    let usable: Vec<_> = devices.controllers.iter().filter(|p| addressable(&devices.controllers, p)).collect();
    let primary = select_gyro_pad(&usable, global)
        .ok_or_else(|| zh("No accessible motion controller", "未找到可读取的运动手柄").to_owned())?;
    let targets = active_target_metadata(&usable, global);
    if let Some(reason) = gyro_gate_warning(gyro_calibration_gate(primary, targets.as_deref())) {
        return Err(reason);
    }
    Ok(primary)
}

/// Offer the same live IMU tester and stationary-bias writer as the controller root,
/// but only for the selected, addressable motion-capable input path.
pub(super) fn wizard_gyro_rows(bp: &BigPicture, devices: &DetectionSnapshot) -> Vec<Row> {
    let primary = match wizard_gyro_device(devices, configured_global_target()) {
        Ok(primary) => primary,
        Err(reason) => return vec![Row::Info { label: zh("Gyro calibration", "陀螺仪校准").into(), value: reason }],
    };
    device_rows(bp, devices, TestOrigin::WizardGyro).into_iter().filter(|r| {
        matches!(r, Row::Button { act: Act::TestController(req), .. } if req.pad.matches(primary))
    }).collect()
}

fn rows_with_global_target(
    bp: &BigPicture,
    devices: &DetectionSnapshot,
    configured_global: Option<EmulatedDevice>,
) -> Vec<Row> {
    let mut out = device_rows(bp, devices, TestOrigin::ExistingRoot);
    if bp.in_game() || bp.playback != Playback::Idle {
        return out;
    }
    let addressable_pads: Vec<&DetectedController> = devices
        .controllers
        .iter()
        .filter(|pad| addressable(&devices.controllers, pad))
        .collect();
    if let Some(primary) = select_gyro_pad(&addressable_pads, configured_global) {
        let active_targets = active_target_metadata(&addressable_pads, configured_global);
        out.push(gyro_calibration_row(primary, active_targets.as_deref()));
    }
    out
}

/// Called before Big Picture handles Guide, shoulders and confirm/back.
pub(in crate::bigpicture) fn input_test(
    bp: &mut BigPicture,
    ui: &mut Ui,
    theme: &Theme,
    s: f32,
    presses: &[(Press, bool)],
    swap: bool,
) -> bool {
    input_test_at(bp, ui, theme, s, presses, swap, Instant::now())
}

fn input_test_at(
    bp: &mut BigPicture, ui: &mut Ui, theme: &Theme, s: f32,
    presses: &[(Press, bool)], swap: bool, now: Instant,
) -> bool {
    if bp.settings.input_test.is_none() {
        return false;
    }
    bp.focus.pause_frame();
    if bp.in_game()
        || bp.playback != Playback::Idle
        || bp.page() != Page::Settings
        || bp.settings.section != CONTROLLER
        || bp.menu.is_some()
        || bp.quick_access.is_some()
        || bp.launch_dialog
    {
        let lost = bp.settings.input_test.as_ref().is_some_and(|test| {
            let view = test.shared.lock().unwrap_or_else(|e| e.into_inner());
            view.disconnected || view.live.is_none()
        });
        if lost && bp.page() == Page::Settings && bp.settings.section == CONTROLLER {
            focus_refresh(bp);
        }
        bp.settings.controller_cache = None;
        bp.settings.stop_input_test();
        bp.pointer_hint = None;
        bp.flash = None;
        ui.ctx().request_repaint();
        return true;
    }

    let test = bp.settings.input_test.as_mut().unwrap();
    let (view, sample) = {
        let mut reader = test.shared.lock().unwrap_or_else(|e| e.into_inner());
        let sample = reader.motion_capture.take();
        (reader.clone(), sample)
    };
    if !test.read_only && let Some(live) = &view.live {
        if live.has_motion && test.pad.has_gyro {
            test.gyro_calibrator.set_has_imu(true);
            if let Some(sample) = sample
                && matches!(test.gyro_calibrator.state(), CalibrationState::Sampling { .. }) {
                if let Ok(CalibrationSampleOutcome::Completed(bias)) = test.gyro_calibrator.push_sample(sample) {
                    test.shared.lock().unwrap_or_else(|e| e.into_inner()).motion_capture.stop();
                    match save_gyro_bias(bias) {
                        Ok(()) => {
                            if let Ok(mut st) = gyro_ui_state().lock() {
                                st.calibrator = GyroCalibrator::with_prior_bias(true, bias);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(kind = ?err.kind(), "gyro calibration was not saved");
                            test.gyro_calibrator = GyroCalibrator::with_prior_bias(true, load_gyro_bias());
                        }
                    }
                }
                ui.ctx().request_repaint();
            }
        } else {
            test.gyro_calibrator.set_has_imu(false);
            test.shared.lock().unwrap_or_else(|e| e.into_inner()).motion_capture.stop();
        }
    }
    let back_key = presses.iter().any(|(p, key)| *p == Press::B && *key);
    test.leaving |= view.exit || back_key || (test.read_only && view.disconnected);
    let can_calibrate = !test.read_only && test.pad.has_gyro && !test.leaving && !view.disconnected
        && view.live.as_ref().is_some_and(|live| live.has_motion);
    let gyro_ui = (!test.read_only).then(|| display::GyroCalUi {
        state: test.gyro_calibrator.state(),
        progress: test.gyro_calibrator.progress(),
        bias: test.gyro_calibrator.bias(),
        can_calibrate,
    });
    // Only the reader can confirm that Back stayed down. A repaint
    // after a stalled or disconnected sample is not a fresh observation.
    let (clicked, calibrate_clicked) =
        display::draw_with_gyro(ui, theme, s, &test.pad, &view, test.calibration, test.leaving, swap, gyro_ui);
    if calibrate_clicked && can_calibrate {
        test.gyro_calibrator.set_has_imu(true);
        if test.gyro_calibrator.start().is_ok() {
            test.shared.lock().unwrap_or_else(|e| e.into_inner()).motion_capture.start();
            ui.ctx().request_repaint();
        }
    }
    test.leaving |= clicked;
    // Drain the launcher queue and key/pointer releases. The host reader
    // suppresses held controls individually until neutral, so a drifting
    // stick or a broken trigger cannot trap the user in the tester.
    let held_selected_back = test.read_only && view.exit && view.live.as_ref().is_some_and(|live| {
        live.raw_buttons & (if swap { 0x1000 } else { 0x2000 }) != 0
    });
    let clear = !held_selected_back && presses.is_empty()
        && ui.input(|i| i.keys_down.is_empty() && !i.pointer.any_down());
    if test.quiet(now, clear) {
        if view.disconnected || view.live.is_none() {
            focus_refresh(bp);
        }
        bp.settings.controller_cache = None;
        bp.settings.stop_input_test();
        bp.pointer_hint = None;
        bp.flash = None;
        ui.ctx().request_repaint();
    } else if test.leaving {
        // Wake once to finish the release barrier. Held buttons and further
        // movement are already covered by event-driven repaint requests.
        if let Some(since) = test.quiet_since {
            ui.ctx()
                .request_repaint_after(QUIET.saturating_sub(now.saturating_duration_since(since)));
        } else if !presses.is_empty() || back_key || clicked {
            ui.ctx().request_repaint();
        }
    }
    true
}

/// Opt-in rendering fixture for the disposable virtual-screen harness only.
/// It has no input subscription or path to send real input.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn fixture(bp: &mut BigPicture, ctx: &Context) {
    use std::{env, path::Path};
    if bp.settings.preview_checked || bp.in_game() || bp.settings.section != CONTROLLER {
        return;
    }
    bp.settings.preview_checked = true;
    if !["AURORA_PAD_FIXTURE", "AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE"]
        .iter()
        .all(|n| env::var(n).as_deref() == Ok("1"))
        || ![
            "--demo",
            "--no-local",
            "--no-auto-login",
            "--separate",
            "--bp-page=settings:5",
        ]
        .iter()
        .all(|arg| env::args_os().any(|actual| actual == *arg))
        || env::var("HOME").as_deref() != Ok("/tmp/home")
        || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
        || ["/dev/input", "/run/dbus/system_bus_socket"]
            .iter()
            .any(|s| Path::new(s).exists())
        || std::fs::read_dir("/dev/dri")
            .is_ok_and(|mut list| list.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().starts_with("card"))))
    {
        return;
    }
    let mut sample = example();
    sample.pad.name = "Odin 3 · Demo".into();
    bp.settings.input_test = Some(sample);
    ctx.request_repaint();
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn example() -> Test {
    let input = LiveInput {
        raw_lx: 0.49,
        raw_ly: 0.44,
        lx: 0.41,
        ly: 0.37,
        raw_rx: -0.13,
        raw_ry: 0.09,
        raw_lt: 0.74,
        lt: 0.68,
        raw_rt: 0.09,
        rt: 0.,
        raw_buttons: 0x1001,
        paddles: [true, false, false, false],
        has_motion: true,
        gyro: [0.2, 0.1, 0.],
        accel: [0.4, 9.5, 1.9],
        ..Default::default()
    };
    let view = View {
        live: Some(input),
        seen: Buttons(0x41001 | 0x4208),
        ..Default::default()
    };
    Test {
        pad: Device {
            id: "test".into(),
            name: "Fixture".into(),
            backend: "SDL3",
            vendor: 0,
            product: 0,
            has_gyro: true,
        },
        shared: Arc::new(Mutex::new(view)),
        _subscription: None,
        leaving: false,
        quiet_since: None,
        calibration: PadCalibration {
            left_deadzone: 0.20,
            right_deadzone: 0.20,
            trigger_threshold: 0.18,
            gyro_enabled: true,
            ..Default::default()
        },
        gyro_calibrator: GyroCalibrator::new(true),
        read_only: false,
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use client::{ConnectionKind, ControllerFamily};

    fn detected(id: &str, name: &str, backend: &'static str, raw_buttons: u16) -> DetectedController {
        DetectedController {
            id: id.into(),
            name: name.into(),
            backend,
            family: ControllerFamily::Xbox,
            vendor_id: 0x045e,
            product_id: 0x02ea,
            connection: ConnectionKind::Wired,
            slot: None,
            battery_percent: None,
            has_rumble: false,
            has_gyro: false,
            live: LiveInput { raw_buttons, ..Default::default() },
        }
    }

    #[test]
    fn sysfs_shadow_does_not_block_back_hold_and_reconnect_requires_reselection() {
        let t0 = Instant::now();
        let chosen = Device::from(&detected("pad-1", "Xbox", "SDL3", 0));
        let mut view = View::default();

        // Live SDL3 pad alongside a same-id sysfs shadow still tracks and arms for Back hold.
        assert!(view.ingest_pads(
            &chosen,
            &[detected("pad-1", "Xbox", "SDL3", 0), detected("pad-1", "Xbox", "sysfs", 0)],
            false,
            t0,
        ));
        assert!(view.live.is_some());
        assert_eq!(view.armed.len(), 1);
        assert!(view.armed[0].backend == "SDL3");

        // Disconnect clears live/seen/opening; a reconnected same-id pad stays disconnected but can arm Back hold to exit.
        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "sysfs", 0)], false, t0 + Duration::from_millis(50)));
        assert!(view.disconnected && view.live.is_none() && view.opening.is_none());
        assert!(view.armed.is_empty());

        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "SDL3", 0)], false, t0 + Duration::from_millis(100)));
        assert!(view.disconnected && view.live.is_none());
        assert_eq!(view.armed.len(), 1);

        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "SDL3", 0x2000)], false, t0 + Duration::from_millis(150)));
        assert!(!view.exit);
        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "SDL3", 0x2000)], false, t0 + Duration::from_millis(150) + HOLD));
        assert!(view.exit);
    }

    #[test]
    fn no_active_test_button_for_missing_or_duplicate_ids() {
        let blank_a = detected("", "  \n ", "SDL3", 0);
        let blank_b = detected("   ", "\t", "SDL3", 0);
        let dup_a = detected("dup", "Pad", "SDL3", 0);
        let dup_b = detected("dup", "Pad", "SDL3", 0);
        let unique = detected("ok-1", "Pad", "SDL3", 0);
        let sysfs_same = detected("ok-1", "Pad", "sysfs", 0);
        let pads = vec![blank_a, blank_b, dup_a, dup_b, unique, sysfs_same];

        assert_eq!(controller_label(&pads[0]), "Xbox");
        let bp = BigPicture::default();
        let snapshot = DetectionSnapshot { backend: "SDL3", controllers: pads, note: None };
        let items = rows(&bp, &snapshot);
        let keys: Vec<_> = items.iter().filter_map(|row| match row {
            Row::Button { key, .. } => Some(key.as_str()),
            _ => None,
        }).collect();
        assert_eq!(keys, ["ctrl-test-ok-1"]);
    }

    #[test]
    fn ambiguous_duplicate_disconnects_immediately_and_cancel_reversal_resets_hold_and_quiet() {
        let t0 = Instant::now();
        let chosen = Device::from(&detected("dup", "Xbox", "SDL3", 0));

        // Two identical matching pads on entry disconnect immediately instead of stalling in `stale`.
        let mut dup_view = View::default();
        assert!(dup_view.ingest_pads(
            &chosen,
            &[detected("dup", "Xbox", "SDL3", 0), detected("dup", "Xbox", "SDL3", 0)],
            false,
            t0,
        ));
        assert!(dup_view.disconnected && !dup_view.stale && dup_view.armed.is_empty());

        // Under swap=true, A (0x1000) is Back; holding B (0x2000) or chord Guide+A (0x1400) must not exit,
        // and releasing before HOLD cancels without carrying timer progress to the next press.
        let mut view = View::default();
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0)], true, t0));
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x2000)], true, t0 + HOLD));
        assert!(!view.exit);
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x1000)], true, t0 + HOLD));
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x1400)], true, t0 + HOLD + Duration::from_millis(500)));
        assert!(!view.exit && view.held.is_none() && view.armed.is_empty());
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x1000)], true, t0 + HOLD + HOLD));
        assert!(!view.exit);
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0)], true, t0 + HOLD * 2 + Duration::from_millis(20)));
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x1000)], true, t0 + HOLD * 2 + Duration::from_millis(40)));
        assert!(!view.exit);
        assert!(view.ingest_pads(&chosen, &[detected("dup", "Xbox", "SDL3", 0x1000)], true, t0 + HOLD * 3 + Duration::from_millis(40)));
        assert!(view.exit);

        // Quiet release barrier resets when input is not clear and only finishes after QUIET.
        let mut test = example();
        test.leaving = true;
        assert!(!test.quiet(t0, true));
        assert!(!test.quiet(t0 + Duration::from_millis(100), false));
        assert!(test.quiet_since.is_none());
        assert!(!test.quiet(t0 + Duration::from_millis(120), true));
        assert!(test.quiet(t0 + Duration::from_millis(120) + QUIET, true));
    }

    #[test]
    fn visible_clamps_axis_extremes_sanitizes_non_finite_and_canonicalizes_negative_zero() {
        let extreme = LiveInput {
            raw_lx: f32::NAN,
            raw_ly: f32::INFINITY,
            lx: f32::NEG_INFINITY,
            ly: -2.5,
            raw_rx: 2.5,
            raw_ry: -0.004,
            rx: -0.0,
            ry: 0.004,
            raw_lt: -0.4,
            lt: 1.7,
            raw_rt: f32::NAN,
            rt: -0.0,
            gyro: [f32::NAN, -5000.0, -0.04],
            accel: [5000.0, f32::INFINITY, -0.0],
            ..Default::default()
        };
        let v = visible(&extreme);
        assert!(v == visible(&extreme));
        assert_eq!((v.raw_lx, v.raw_ly, v.lx, v.ly), (0.0, 0.0, 0.0, -1.0));
        assert_eq!((v.raw_rx, v.raw_ry, v.rx, v.ry), (1.0, 0.0, 0.0, 0.0));
        assert_eq!((v.raw_lt, v.lt, v.raw_rt, v.rt), (0.0, 1.0, 0.0, 0.0));
        assert_eq!(v.gyro, [0.0, -999.0, 0.0]);
        assert_eq!(v.accel, [999.0, 0.0, 0.0]);
        for zero in [v.raw_ry, v.rx, v.rt, v.gyro[2], v.accel[2]] {
            assert_eq!(zero.to_bits(), 0.0_f32.to_bits());
        }
    }

    #[test]
    fn device_lost_mid_interaction_clears_state_and_sanitizes_labels() {
        let t0 = Instant::now();
        let chosen = Device::from(&detected("pad-1", "Xbox", "SDL3", 0));
        let mut view = View::default();

        // Enumeration boundary -> device appears -> active button & Back hold -> lost mid-interaction.
        assert!(view.ingest_pads(&chosen, &[], false, t0));
        assert!(view.stale && !view.disconnected && view.live.is_none());
        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "SDL3", 0)], false, t0 + Duration::from_millis(20)));
        assert!(!view.stale && view.live.is_some());
        assert!(view.ingest_pads(&chosen, &[detected("pad-1", "Xbox", "SDL3", 0x2001)], false, t0 + Duration::from_millis(40)));
        assert_eq!(view.seen.0, 0x2001);
        assert!(view.held.is_some());

        // Device unplugged while Back is held: clears live/seen/opening/held/stale immediately.
        let backup = detected("pad-2", "DualSense\nEdge", "SDL3", 0);
        assert_eq!(controller_label(&backup), "DualSense Edge");
        let mut unnamed_generic = detected("pad-3", " \t\n ", "SDL3", 0);
        unnamed_generic.family = ControllerFamily::Generic;
        assert_eq!(controller_label(&unnamed_generic), t!("Generic"));
        let unnamed_xbox = detected("pad-4", "\r\n", "SDL3", 0);
        assert_eq!(controller_label(&unnamed_xbox), ControllerFamily::Xbox.label());

        assert!(view.ingest_pads(&chosen, &[backup], false, t0 + Duration::from_millis(200)));
        assert!(view.disconnected && !view.stale && view.live.is_none());
        assert_eq!(view.seen.0, 0);
        assert!(view.opening.is_none() && view.held.is_none() && !view.exit);
        assert_eq!(view.armed.len(), 1);
        assert_eq!(view.armed[0].id, "pad-2");
    }

    #[test]
    fn empty_inventory_and_blank_chosen_id_handle_transitions_safely() {
        let bp = BigPicture::default();
        let empty_snap = DetectionSnapshot { backend: "SDL3", controllers: Vec::new(), note: None };
        assert!(rows(&bp, &empty_snap).is_empty());

        let t0 = Instant::now();
        let blank_chosen = Device::from(&detected("   ", "Blank", "SDL3", 0));
        let mut view = View::default();
        assert!(view.ingest_pads(&blank_chosen, &[], false, t0));
        assert!(view.disconnected && !view.stale && view.live.is_none());
    }

    #[test]
    fn multi_controller_hotplug_clears_motion_reason_and_requires_neutral_before_exit() {
        let t0 = Instant::now();
        let chosen = Device::from(&detected("pad-1", "Xbox", "SDL3", 0));
        let mut view = View {
            motion_reason: MotionReason::VirtualXbox360 { target_profile: "xb360".into() },
            ..Default::default()
        };

        // Two pads connected: pad-1 live, pad-2 neutral -> both armed.
        assert!(view.ingest_pads(
            &chosen,
            &[detected("pad-1", "Xbox", "SDL3", 0), detected("pad-2", "DualSense", "SDL3", 0)],
            false,
            t0,
        ));
        assert!(view.live.is_some());
        assert_eq!(view.armed.len(), 2);

        // pad-1 unplugs while pad-3 hotplugs with Back already held; pad-2 stays neutral.
        assert!(view.ingest_pads(
            &chosen,
            &[detected("pad-3", "Switch", "SDL3", 0x2000), detected("pad-2", "DualSense", "SDL3", 0)],
            false,
            t0 + Duration::from_millis(50),
        ));
        assert!(view.disconnected && view.live.is_none());
        assert_eq!(view.motion_reason, MotionReason::HardwareUnavailable);
        assert_eq!(view.armed.len(), 1);
        assert_eq!(view.armed[0].id, "pad-2");

        // pad-3 keeping Back held cannot trigger exit because it never reported neutral.
        assert!(!view.ingest_pads(
            &chosen,
            &[detected("pad-3", "Switch", "SDL3", 0x2000), detected("pad-2", "DualSense", "SDL3", 0)],
            false,
            t0 + Duration::from_millis(50) + HOLD,
        ));
        assert!(!view.exit);
    }

    #[test]
    fn inputplumber_target_classification_sanitizes_and_deduplicates_read_only_tokens() {
        let mut xb360 = Device::from(&detected("sdl-1", "Microsoft X-Box 360 pad", "SDL3", 0));
        xb360.vendor = 0x045e;
        xb360.product = 0x028e;
        xb360.has_gyro = false;

        let messy = vec![
            "  XB360\n".into(),
            "xb360".into(),
            "\u{202e}Deck-UHID\t".into(),
            "KEYBOARD".into(),
            "Mouse".into(),
            "   ".into(),
        ];
        assert_eq!(
            classify_motion_reason(&xb360, Some(&messy)),
            MotionReason::VirtualXbox360 {
                target_profile: "deck-uhid, xb360".into(),
            }
        );

        let alt = vec!["Xbox360".into()];
        assert_eq!(
            classify_motion_reason(&xb360, Some(&alt)),
            MotionReason::VirtualXbox360 {
                target_profile: "xbox360".into(),
            }
        );

        // A sysfs row is never classified as a live virtual Xbox 360 stream.
        let mut sysfs_xb = xb360.clone();
        sysfs_xb.backend = "sysfs";
        assert_eq!(
            classify_motion_reason(&sysfs_xb, Some(&alt)),
            MotionReason::HardwareUnavailable
        );
    }

    #[test]
    fn gyro_calibration_gate_warns_for_xb360_and_xbox_series_and_allows_deck_or_ds5() {
        let mut xb360 = detected("pad-xb360", "Microsoft X-Box 360 pad", "SDL3", 0);
        xb360.vendor_id = 0x045e;
        xb360.product_id = 0x028e;
        xb360.has_gyro = false;
        let xb360_gate = gyro_calibration_gate(&xb360, Some(&["xb360".into(), "keyboard".into()]));
        assert_eq!(
            xb360_gate,
            GyroCalibrationGate::NoTargetMotion {
                target: EmulatedDevice::Xbox360,
            }
        );
        xb360.has_gyro = true; // stale aggregate metadata must not turn xb360 into an IMU
        assert_eq!(gyro_calibration_gate(&xb360, Some(&["deck-uhid".into(), "xb360".into()])), xb360_gate);
        let xb360_warn = gyro_gate_warning(xb360_gate).expect("xb360 must emit warning");
        assert!(xb360_warn.contains("xb360"));

        let mut series = detected("pad-series", "Xbox Series Controller", "SDL3", 0);
        series.vendor_id = 0x045e;
        series.product_id = 0x0b12;
        series.has_gyro = false;
        let series_gate = gyro_calibration_gate(
            &series,
            Some(&["xbox-series".into(), "keyboard".into(), "mouse".into(), "touchpad".into()]),
        );
        assert_eq!(
            series_gate,
            GyroCalibrationGate::NoTargetMotion {
                target: EmulatedDevice::XboxSeries,
            }
        );
        let series_warn = gyro_gate_warning(series_gate).expect("xbox-series must emit warning");
        assert!(series_warn.contains("xbox-series"));

        let mut deck = detected("pad-deck", "Steam Deck", "SDL3", 0);
        deck.vendor_id = 0x28de;
        deck.product_id = 0x1205;
        deck.has_gyro = true;
        assert_eq!(
            gyro_calibration_gate(&deck, Some(&["deck-uhid".into(), "keyboard".into(), "mouse".into()])),
            GyroCalibrationGate::Ready
        );
        assert!(gyro_gate_warning(GyroCalibrationGate::Ready).is_none());

        let mut ds5 = detected("pad-ds5", "DualSense Wireless Controller", "SDL3", 0);
        ds5.vendor_id = 0x054c;
        ds5.product_id = 0x0ce6;
        ds5.has_gyro = true;
        assert_eq!(
            gyro_calibration_gate(&ds5, Some(&["ds5".into(), "keyboard".into(), "mouse".into()])),
            GyroCalibrationGate::Ready
        );

        // Verify rows() emits the gated gyro calibration choice for an addressable pad.
        let bp = BigPicture::default();
        let snap = DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![series],
            note: None,
        };
        let items = rows_with_global_target(&bp, &snap, None);
        let gyro_row = items.iter().find_map(|row| match row {
            Row::Choice { key, note, .. } if key == "ctrl-gyro-calibration" => Some(note.as_str()),
            _ => None,
        });
        assert!(gyro_row.is_some_and(|n| n.contains("xbox-series")));
    }

    #[test]
    fn gyro_gate_prefers_motion_pad_and_effective_global_over_auxiliary_xb360() {
        let mut xb360 = detected("pad-xb360", "Microsoft X-Box 360 pad", "SDL3", 0);
        xb360.vendor_id = 0x045e;
        xb360.product_id = 0x028e;
        xb360.has_gyro = false;

        let mut deck = detected("pad-deck", "Steam Deck", "SDL3", 1);
        deck.vendor_id = 0x28de;
        deck.product_id = 0x1205;
        deck.has_gyro = true;

        // Even when xb360 is enumerated first (aurora-pad order), deck-uhid + global DeckUhid is Ready.
        let pads = [&xb360, &deck];
        let picked = select_gyro_pad(&pads, Some(EmulatedDevice::DeckUhid)).expect("picked pad");
        assert_eq!(picked.id, "pad-deck");
        let targets = active_target_metadata(&pads, Some(EmulatedDevice::DeckUhid));
        assert_eq!(
            gyro_calibration_gate(picked, targets.as_deref()),
            GyroCalibrationGate::Ready
        );

        // When global target is explicitly set to Xbox360, honestly report NoTargetMotion.
        let xb_targets = active_target_metadata(&pads, Some(EmulatedDevice::Xbox360));
        assert_eq!(
            gyro_calibration_gate(picked, xb_targets.as_deref()),
            GyroCalibrationGate::NoTargetMotion {
                target: EmulatedDevice::Xbox360,
            }
        );
    }

    #[test]
    fn gyro_calibration_transitions_idle_sampling_completed_and_persists_bias() {
        let mut cal = GyroCalibrator::with_params(true, 4, 15.0);
        assert_eq!(cal.state(), CalibrationState::Idle);
        cal.start().expect("start calibration");
        assert!(matches!(
            cal.state(),
            CalibrationState::Sampling {
                collected: 0,
                target: 4,
                ..
            }
        ));
        let mut final_bias = None;
        for sample in [
            [0.2_f32, -0.4, 0.1],
            [0.4_f32, -0.2, 0.3],
            [0.3_f32, -0.3, 0.2],
            [0.3_f32, -0.3, 0.2],
        ] {
            if let Ok(CalibrationSampleOutcome::Completed(bias)) = cal.push_sample(sample) {
                final_bias = Some(bias);
            }
        }
        assert_eq!(cal.state(), CalibrationState::Completed);
        let bias = final_bias.expect("calibration should complete");
        assert!(bias.calibrated);
        assert!((bias.offset_deg_s[0] - 0.3).abs() < 0.01);
        assert!((bias.offset_deg_s[1] + 0.3).abs() < 0.01);
        assert!((bias.offset_deg_s[2] - 0.2).abs() < 0.01);

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("aurora-gyro-bias-test-{unique}"));
        let path = dir.join(GYRO_BIAS_FILENAME);
        std::fs::create_dir_all(&dir).unwrap();
        let untouched = path.with_extension("json.tmp");
        std::fs::write(&untouched, b"another writer").unwrap();
        save_gyro_bias_to_path(&path, bias).expect("save gyro bias");
        assert_eq!(std::fs::read(&untouched).unwrap().as_slice(), b"another writer");
        let loaded = load_gyro_bias_from_path(&path);
        assert_eq!(loaded, bias);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
