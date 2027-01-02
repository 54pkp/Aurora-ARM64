//! The controller tester consumes only launcher navigation. It never grabs a
//! controller or restarts SDL. Stationary calibration only updates the
//! live selected device's IMU generation; it never writes a global bias.
mod details;
mod display;
#[cfg(test)]
mod tests;

use super::{Act, BigPicture, CONTROLLER, ChoiceChange, Page, Row, current_controller_panel, choice, keyed_menu_step, menu_step};
use crate::bigpicture::{Playback, input::Press};
use super::pad_details::{addressable, controller_label, controller_test_row_key, is_sysfs};
use super::controller_wizard::MotionFailure;
use client::pads::{apply_gyro_calibration, gyro_calibration_snapshot, GyroCalibrationScope,
    GyroActivationCapabilities, GyroActivationCapability, GyroActivationReceipt};
use client::pads::emulation::EmulatedDevice;
use client::pads::gyro::{
    CalibrationSampleOutcome, CalibrationState, GyroActivation, GyroBias, GyroBehavior, GyroCalibrator, GyroConfig,
    activation_buttons, check_controller_imu,
};
use client::{DetectedController, DetectionSnapshot, LiveInput, PadCalibration};
use egui::{Context, Id, Ui};
use i18n::t;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ui::{Theme, icons};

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

const GYRO_BEHAVIORS: [GyroBehavior; 5] = [
    GyroBehavior::Off,
    GyroBehavior::AsRightStick,
    GyroBehavior::AsLeftStick,
    GyroBehavior::AsMouse,
    GyroBehavior::AsDpad,
];

fn gyro_behavior_label(behavior: GyroBehavior) -> &'static str {
    match behavior {
        GyroBehavior::Off => t!("Off"),
        GyroBehavior::AsRightStick => t!("As Right Stick"),
        GyroBehavior::AsLeftStick => t!("As Left Stick"),
        GyroBehavior::AsMouse => t!("As Mouse"),
        GyroBehavior::AsDpad => t!("As D-Pad"),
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
        GyroCalibrationGate::NoTargetMotion { target } => Some(t!(
            "Warning: {target} ({id}) virtual target lacks native gyro. Switch to Steam Deck (deck-uhid) or DualSense (ds5) to calibrate.",
            target = target.label(), id = target.inputplumber_target_id()
        )),
        GyroCalibrationGate::NoHardwareImu => Some(
            t!("No IMU sensor detected on this controller; gyro calibration unavailable.")
            .to_owned(),
        ),
    }
}

fn gyro_mapping_save_failed() -> &'static std::sync::atomic::AtomicBool {
    static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    &FAILED
}

fn update_gyro_mapping(update: impl FnOnce(&mut GyroConfig)) {
    let mut config = client::pads::gyro_config();
    update(&mut config);
    save_gyro_mapping(config);
}

fn save_gyro_mapping(config: GyroConfig) {
    let saved = client::pads::reload_gyro_config(config);
    gyro_mapping_save_failed().store(saved.is_err(), std::sync::atomic::Ordering::Relaxed);
    if let Err(err) = saved {
        tracing::warn!(kind = ?err.kind(), "gyro mapping was not saved");
    }
}

// Calibration of the virtual controller and configuring a native game-only
// relative pointer are different capabilities. Off is always a safe rollback;
// a non-motion virtual target can use As Mouse only with the independently
// observed current native IMU source. This is never a sink/foreground grant.
fn gyro_behavior_selectable(behavior: GyroBehavior, gate: GyroCalibrationGate, native_imu: bool) -> bool {
    behavior == GyroBehavior::Off || gate == GyroCalibrationGate::Ready
        || (behavior == GyroBehavior::AsMouse && native_imu
            && matches!(gate, GyroCalibrationGate::NoTargetMotion { .. }))
}

fn gyro_behavior_options(current: GyroBehavior, gate: GyroCalibrationGate, native_imu: bool) -> Vec<GyroBehavior> {
    GYRO_BEHAVIORS.into_iter().filter(|mode| *mode == current
        || gyro_behavior_selectable(*mode, gate, native_imu)).collect()
}

fn gyro_mapping_note(behavior: GyroBehavior, gate: GyroCalibrationGate,
    bias: Option<GyroBias>, save_failed: bool) -> String
{
    // Non-Off readback is loaded from or published only after a successful
    // save. Off is deliberately published early for fail-safe cancellation,
    // so a failed save is never represented as a persisted preference.
    // Settings only exists outside running gameplay (rows_with_global_target).
    // It cannot hold the compositor's current foreground/relative-sink lease.
    let mut parts = Vec::new();
    if save_failed {
        parts.push(t!("Gyro mapping could not be saved.").to_owned());
    } else if behavior.is_enabled() {
        parts.push(t!("Gyro mapping saved; runtime output is not verified here.").to_owned());
    }
    if behavior == GyroBehavior::AsMouse {
        parts.push(t!("Mouse output is not available through the virtual gamepad.").to_owned());
        parts.push(t!("Mouse mode requires an authorized native foreground game and relative pointer output.").to_owned());
    }
    // Calibration reports only the currently observed device/source bias;
    // it must not replace the mapping/relative-route status or prove delivery.
    if let Some(warning) = gyro_gate_warning(gate) {
        parts.push(warning);
    } else if let Some(bias) = bias.filter(|b| b.calibrated) {
        parts.push(t!("Zero-drift calibrated ({x}, {y}, {z} deg/s)",
            x = format!("{:+.2}", bias.offset_deg_s[0]),
            y = format!("{:+.2}", bias.offset_deg_s[1]),
            z = format!("{:+.2}", bias.offset_deg_s[2])));
    } else {
        parts.push(t!("Left/Right switches gyro mode; open input test to sample stationary zero-drift bias.").to_owned());
    }
    parts.join(" · ")
}

fn gyro_calibration_row(
    cfg: GyroConfig, gate: GyroCalibrationGate, bias: Option<GyroBias>,
    save_failed: bool, receipt: Option<GyroActivationReceipt>,
) -> Row {
    let native_imu = receipt.as_ref().is_some_and(|r| r.allows_now(GyroActivation::AlwaysOn));
    let shown = gyro_behavior_options(cfg.behavior, gate, native_imu);
    let idx = shown.iter().position(|b| *b == cfg.behavior).unwrap_or(0);
    let entries = shown.iter().map(|b| {
        let key = GYRO_BEHAVIORS.iter().position(|candidate| candidate == b).unwrap_or(0);
        (format!("gyro-behavior-{key}"), gyro_behavior_label(*b).to_owned())
    }).collect::<Vec<_>>();
    let note = gyro_mapping_note(cfg.behavior, gate, bias, save_failed);
    choice(
        "ctrl-gyro-calibration",
        t!("Gyro calibration"),
        &note,
        gyro_behavior_label(cfg.behavior).to_owned(),
        idx == 0,
        idx + 1 >= shown.len(),
        keyed_menu_step(entries, Some(idx), move |_, _, ctx, change| {
            let mut live = client::pads::gyro_config();
            // No stale menu may reinterpret an index under another saved
            // selection. Turning Off remains possible after source loss.
            if live.behavior == cfg.behavior {
                let next = match change {
                    ChoiceChange::Pick(i) => shown.get(i).copied(),
                    ChoiceChange::Step(_) => shown.get(change.index(shown.len(), idx)).copied(),
                };
                if let Some(next) = next {
                    let fresh_native = receipt.as_ref().is_some_and(|r| r.allows_now(GyroActivation::AlwaysOn));
                    let source_current = receipt.as_ref().is_none_or(|_| fresh_native);
                    if gyro_behavior_selectable(next, gate, fresh_native)
                        && (next == GyroBehavior::Off || source_current)
                        && (next != live.behavior
                            || gyro_mapping_save_failed().load(std::sync::atomic::Ordering::Relaxed))
                    {
                        live.behavior = next;
                        save_gyro_mapping(live);
                    }
                }
            }
            // Saving preference cannot authorize or claim runtime output,
            // nor override the independent motion-enable configuration.
            ctx.request_repaint();
        }),
    )
}

const GYRO_ACTIVATIONS: [GyroActivation; 7] = [
    GyroActivation::AlwaysOn,
    GyroActivation::LeftTriggerPull,
    GyroActivation::RightTriggerPull,
    GyroActivation::StickTouch,
    GyroActivation::BackPaddle,
    GyroActivation::ButtonHold,
    GyroActivation::ButtonNotHeld,
];

fn gyro_activation_name(mode: GyroActivation) -> &'static str {
    match mode {
        GyroActivation::AlwaysOn => t!("Always On"),
        GyroActivation::LeftTriggerPull => t!("Left Trigger Full/Soft Pull"),
        GyroActivation::RightTriggerPull => t!("Right Trigger Full/Soft Pull"),
        // The currently observable capacitive source is the actual trackpad.
        GyroActivation::StickTouch => t!("Trackpad Touch"),
        GyroActivation::BackPaddle => t!("Back Grip Paddle"),
        GyroActivation::ButtonHold => t!("Button Hold"),
        GyroActivation::ButtonNotHeld => t!("Released"),
    }
}

// Mask identities come exclusively from the same physical-input contract
// as the gyro poller. No guessed button numbers or remapped actions.
fn gyro_activation_button_choices() -> Vec<(u16, &'static str)> {
    std::iter::once((0, t!("Unbound")))
        .chain(activation_buttons().iter().map(|&(name, mask)| {
            let label = match name {
                "L1" => t!("LB"),
                "R1" => t!("RB"),
                _ => i18n::tr(name),
            };
            (mask, label)
        }))
        .collect()
}

fn gyro_activation_button_index(choices: &[(u16, &str)], mask: u16) -> usize {
    choices.iter().position(|(value, _)| *value == mask).unwrap_or(0)
}

fn next_gyro_activation_button(config: GyroConfig, change: ChoiceChange) -> Option<u16> {
    // A picker left open while the activation mode changes cannot bind a
    // button for that obsolete mode. Dismissal does not dispatch a change.
    if !config.activation.requires_button() {
        return None;
    }
    let choices = gyro_activation_button_choices();
    let current = gyro_activation_button_index(&choices, config.activation_button_mask);
    let index = match change {
        ChoiceChange::Pick(index) => index,
        ChoiceChange::Step(_) => change.index(choices.len(), current),
    };
    choices.get(index).map(|(mask, _)| *mask)
}

fn gyro_activation_button_row(config: GyroConfig, save_failed: bool, receipt:Option<GyroActivationReceipt>) -> Row {
    let choices = gyro_activation_button_choices();
    let selected = gyro_activation_button_index(&choices, config.activation_button_mask);
    let presented_mode = config.activation;
    let note = if save_failed {
        t!("Gyro mapping could not be saved.")
    } else if selected == 0 {
        t!("No activation button is assigned.")
    } else {
        ""
    };
    choice(
        "ctrl-gyro-activation-button", gyro_activation_name(presented_mode), note,
        choices[selected].1.to_owned(), selected == 0, selected + 1 == choices.len(),
        keyed_menu_step(
            choices.iter().map(|(mask, label)| (format!("{mask:04x}"), (*label).to_owned())),
            Some(selected),
            move |_, _, ctx, change| {
                let mut config = client::pads::gyro_config();
                // A held popup cannot retarget the inverse gate. Reverse
                // changes also require the current exact native receipt.
                if config.activation != presented_mode || receipt.as_ref()
                    .map_or(presented_mode == GyroActivation::ButtonNotHeld, |r| !r.allows_now(presented_mode)) {
                    ctx.request_repaint();
                    return;
                }
                if let Some(mask) = next_gyro_activation_button(config, change) {
                    // Read a fresh configuration at dispatch, and let the
                    // existing reload/save path publish the actual readback.
                    // A failed save remains visible, including a retry of
                    // the same currently observed choice.
                    if mask != config.activation_button_mask
                        || gyro_mapping_save_failed().load(std::sync::atomic::Ordering::Relaxed)
                    {
                        config.activation_button_mask = mask;
                        save_gyro_mapping(config);
                    }
                    ctx.request_repaint();
                }
            },
        ),
    )
}

fn nearest_gyro_setting<const N: usize>(value: f32, choices: &[(f32, &'static str); N]) -> usize {
    choices.iter().enumerate().min_by(|(_, a), (_, b)| {
        (a.0 - value).abs().total_cmp(&(b.0 - value).abs())
    }).map_or(0, |(i, _)| i)
}

fn gyro_activation_modes(current:GyroActivation,caps:GyroActivationCapabilities)->Vec<GyroActivation>{
    // The current saved value must stay visible even if its physical source
    // is missing/unknown. Other unavailable modes are not selectable entries.
    GYRO_ACTIVATIONS.into_iter().filter(|mode|*mode==current
        || caps.for_mode(*mode)==GyroActivationCapability::Supported).collect()
}

fn gyro_activation_pick(current:GyroActivation,shown:&[GyroActivation],change:ChoiceChange)->Option<GyroActivation>{
    let from=shown.iter().position(|mode|*mode==current)?;
    let index=match change {
        ChoiceChange::Pick(i)=>i,
        ChoiceChange::Step(_)=>change.index(shown.len(),from),
    };
    shown.get(index).copied().filter(|mode|*mode!=current)
}

fn gyro_activation_note(cfg:GyroConfig,save_failed:bool,caps:GyroActivationCapabilities)->String{
    let mut note=if save_failed {
        t!("Gyro mapping could not be saved.").to_owned()
    } else if cfg.activation.requires_button() && cfg.activation_button_mask==0 {
        t!("No activation button is assigned.").to_owned()
    } else {String::new()};
    for mode in [GyroActivation::StickTouch,GyroActivation::BackPaddle] {
        let reason=match caps.for_mode(mode) {
            GyroActivationCapability::Supported=>continue,
            GyroActivationCapability::Missing=>t!("Not supported on this device"),
            GyroActivationCapability::Unknown=>t!("Unknown"),
        };
        if !note.is_empty(){note.push_str(" · ");}
        note.push_str(&format!("{}: {reason}",gyro_activation_name(mode)));
    }
    note
}

fn gyro_mapping_rows(receipt:Option<GyroActivationReceipt>) -> Vec<Row> {
    // Use the same exact controller receipt selected above, never a global
    // default SDL handle, model-key or current state of a button/finger.
    let caps=receipt.as_ref().map_or_else(GyroActivationCapabilities::default,|r|r.capabilities());
    gyro_mapping_rows_for_capabilities(
        client::pads::gyro_config(),
        gyro_mapping_save_failed().load(std::sync::atomic::Ordering::Relaxed),
        caps,receipt,
    )
}

#[cfg(test)]
fn gyro_mapping_rows_for(cfg:GyroConfig,save_failed:bool)->Vec<Row>{
    gyro_mapping_rows_for_capabilities(cfg,save_failed,GyroActivationCapabilities{
        trackpad_touch:GyroActivationCapability::Supported,back_paddle:GyroActivationCapability::Supported,
    },None)
}

const SENSITIVITY: [(f32, &str); 11] = [
    (0.1, "0.1×"), (0.25, "0.25×"), (0.5, "0.5×"), (0.75, "0.75×"),
    (1.0, "1.0×"), (1.25, "1.25×"), (1.5, "1.5×"), (2.0, "2.0×"),
    (3.0, "3.0×"), (4.0, "4.0×"), (5.0, "5.0×"),
];
const DEADZONE: [(f32, &str); 11] = [
    (0.0, "0 °/s"), (0.5, "0.5 °/s"), (1.0, "1 °/s"), (2.0, "2 °/s"),
    (3.0, "3 °/s"), (5.0, "5 °/s"), (8.0, "8 °/s"), (12.0, "12 °/s"),
    (20.0, "20 °/s"), (30.0, "30 °/s"), (45.0, "45 °/s"),
];

// The managed reader has no SDL handle. Its generation is the only device
// identity; neither a model string nor a separate test's offset is a grant.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod odin_game {
    use super::*;
    use super::super::{Action, Frame, act, controller, toggle_enabled};
    use client::pads::{
        GyroOutputCapability, OdinGyroCalibration as BiasState, OdinGyroCalibrationAction as BiasAction,
        odin_gyro_game_calibration,
    };
    type Game = (u64, u64, u32, u64);

    #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
    struct Scope {
        game: Game,
        generation: u64,
        epochs: (u64, u64),
        wake: u64,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Visit {
        game: Game,
        epochs: (u64, u64),
        wake: u64,
    }

    impl Visit {
        fn scope(self, generation: u64) -> Scope {
            Scope { game: self.game, generation, epochs: self.epochs, wake: self.wake }
        }
    }

    // Identification can keep a truthful status in the current visit, but only
    // the current producer generation can offer the existing scoped editor.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum GameMotionRoute { Unrelated, Withdrawn, Native(u64) }

    fn game_motion_route(
        visit: Visit,
        previous: Option<Visit>,
        identified: bool,
        generation: Option<u64>,
    ) -> GameMotionRoute {
        if let Some(generation) = generation.filter(|g| *g != 0) {
            GameMotionRoute::Native(generation)
        } else if identified || previous == Some(visit) {
            GameMotionRoute::Withdrawn
        } else {
            GameMotionRoute::Unrelated
        }
    }

    fn game_motion_rows(
        route: GameMotionRoute,
        editor_rows: impl FnOnce(u64) -> Vec<Row>,
    ) -> Option<Vec<Row>> {
        match route {
            GameMotionRoute::Unrelated => None,
            GameMotionRoute::Withdrawn => Some(vec![
                Row::Info {
                    label: t!("Odin gyro as mouse").into(),
                    value: t!("Input unavailable").into(),
                },
                BiasCard::Unavailable.status_row(),
            ]),
            GameMotionRoute::Native(generation) => Some(editor_rows(generation)),
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum BiasCard {
        Disarmed,
        Unavailable,
        Current(BiasState),
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum BiasButton {
        Start,
        Cancel,
        Clear,
    }

    impl BiasCard {
        fn read(armed: bool, inspect: impl FnOnce() -> Option<BiasState>) -> Self {
            if !armed {
                return Self::Disarmed;
            }
            match inspect() {
                Some(BiasState::Applied { offset_deg_s })
                    if offset_deg_s.iter().any(|v| !v.is_finite()) => Self::Unavailable,
                Some(BiasState::Sampling { collected, target })
                    if target == 0 || collected > target => Self::Unavailable,
                Some(state) => Self::Current(state),
                None => Self::Unavailable,
            }
        }

        fn tuning_reason(self) -> Option<&'static str> {
            match self {
                Self::Disarmed | Self::Current(BiasState::Idle) => None,
                Self::Current(BiasState::Waiting | BiasState::Moving | BiasState::Sampling { .. }) =>
                    Some(t!("Cancel calibration before changing game gyro settings.")),
                Self::Current(BiasState::Applied { .. }) =>
                    Some(t!("Clear game gyro calibration before changing settings.")),
                // An unavailable calibration does not itself disable an
                // otherwise available configuration. The actual arm lock
                // still refuses any surviving pending/applied request.
                Self::Unavailable => None,
            }
        }

        fn button(self) -> Option<BiasButton> {
            match self {
                Self::Disarmed | Self::Unavailable => None,
                Self::Current(BiasState::Idle) => Some(BiasButton::Start),
                Self::Current(BiasState::Waiting | BiasState::Moving | BiasState::Sampling { .. }) =>
                    Some(BiasButton::Cancel),
                Self::Current(BiasState::Applied { .. }) => Some(BiasButton::Clear),
            }
        }

        fn status_row(self) -> Row {
            let value = match self {
                Self::Disarmed => t!("Enable Odin gyro as mouse for this game first.").into(),
                Self::Unavailable => t!("Gyro calibration is unavailable.").into(),
                Self::Current(BiasState::Idle) => t!("No gyro bias is applied to this game.").into(),
                Self::Current(BiasState::Waiting) =>
                    t!("Return to the game and keep the controller still. Calibration has 15 seconds from Start.").into(),
                Self::Current(BiasState::Moving) =>
                    t!("Controller moved. Keep it still to continue.").into(),
                Self::Current(BiasState::Sampling { collected, target }) =>
                    t!("Keep the controller still · {collected}/{target}", collected=collected, target=target),
                Self::Current(BiasState::Applied { offset_deg_s: [x, y, z] }) =>
                    format!("{} · {x:+.2}, {y:+.2}, {z:+.2} °/s", t!("Applied to the foreground game")),
            };
            Row::Info { label: t!("Gyro calibration").into(), value }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
    struct BiasVisit {
        scope: Scope,
        page_epoch: u64,
    }

    impl BiasVisit {
        fn key(self, button: BiasButton) -> String {
            let verb = match button {
                BiasButton::Start => "start",
                BiasButton::Cancel => "cancel",
                BiasButton::Clear => "clear",
            };
            format!("ctrl-odin-game-calibration-{verb}-{:x}", Id::new(self).value())
        }

        fn focus_id(self, button: BiasButton) -> Id {
            controller::controller_calibration_row_id(&self.key(button))
        }

        fn focus_successor(self, previous: Option<Id>, button: BiasButton) -> Option<String> {
            // Preserve only focus on this visit's action, never on a retired
            // connection or page. The settings roster drains the old input edge.
            let previous = previous?;
            (previous != self.focus_id(button)
                && [BiasButton::Start, BiasButton::Cancel, BiasButton::Clear]
                    .into_iter().any(|b| self.focus_id(b) == previous))
                .then(|| self.key(button))
        }

        fn row(self, button: BiasButton) -> Row {
            let label = match button {
                BiasButton::Start => t!("Calibrate"),
                BiasButton::Cancel => t!("Cancel calibration"),
                BiasButton::Clear => t!("Clear game gyro calibration"),
            };
            controller::panel_button(&self.key(button), icons::CONTROLLER, label,
                act(move |bp, f, ctx| {
                    let current = action_scope(bp, f, ctx).map(|scope| Self {
                        scope,
                        page_epoch: bp.page_focus_epoch,
                    });
                    if current != Some(self) {
                        return;
                    }
                    let accepted = self.invoke(current, button, game_bias);
                    if !accepted {
                        f.actions.push(Action::Toast(t!("Gyro calibration is unavailable.").into()));
                    }
                    ctx.request_repaint();
                }))
        }

        fn insert_controls(self, rows: &mut Vec<Row>, card: BiasCard) -> Option<BiasButton> {
            let button = card.button();
            if let Some(button) = button {
                // Do not move the hit rectangle when the status below wraps.
                rows.insert(1, self.row(button));
            }
            rows.insert(if button.is_some() { 2 } else { 1 }, card.status_row());
            button
        }

        fn invoke(self, current: Option<Self>, button: BiasButton,
            mut call: impl FnMut(Scope, BiasAction) -> Option<BiasState>) -> bool
        {
            if current != Some(self) {
                return false;
            }
            // A stale Start/Cancel/Clear cannot turn into another action just
            // because the producer changed phase between paint and activation.
            if BiasCard::read(true, || call(self.scope, BiasAction::Inspect)).button() != Some(button) {
                return false;
            }
            let action = match button {
                BiasButton::Start => BiasAction::Start,
                BiasButton::Cancel => BiasAction::Cancel,
                BiasButton::Clear => BiasAction::Clear,
            };
            matches!((button, call(self.scope, action)),
                (BiasButton::Start, Some(BiasState::Waiting))
                | (BiasButton::Cancel | BiasButton::Clear, Some(BiasState::Idle)))
        }
    }

    fn game_bias(scope: Scope, action: BiasAction) -> Option<BiasState> {
        // The native game owner adds the compositor foreground epoch and
        // original stationary sample deadline. Inspect never requests a test
        // reader, starts sampling, or renews the one 15-second game request.
        odin_gyro_game_calibration(scope.generation, scope.game, action)
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    struct Editor {
        scope: Scope,
        config: GyroConfig,
        armed: bool,
    }

    fn supported_button(mask: u16) -> bool {
        mask == 0 || activation_buttons().iter().any(|&(name, value)| value == mask
            && matches!(name, "A" | "B" | "X" | "Y" | "L1" | "R1"))
    }

    fn buttons() -> Vec<(u16, &'static str)> {
        gyro_activation_button_choices().into_iter().filter(|(mask, _)| supported_button(*mask)).collect()
    }

    const MODES: [GyroActivation; 5] = [
        GyroActivation::AlwaysOn, GyroActivation::LeftTriggerPull,
        GyroActivation::RightTriggerPull, GyroActivation::ButtonHold,
        GyroActivation::ButtonNotHeld,
    ];

    fn seed(config: GyroConfig) -> GyroConfig {
        let mut config = config.clamped();
        config.behavior = GyroBehavior::AsMouse;
        if !MODES.contains(&config.activation) {
            // An unavailable physical trigger must never become Always On.
            config.activation = GyroActivation::ButtonHold;
            config.activation_button_mask = 0;
        }
        if !supported_button(config.activation_button_mask) {
            config.activation_button_mask = 0;
        }
        config
    }

    fn valid(config: GyroConfig) -> bool {
        config == seed(config) && (!config.activation.requires_button()
            || config.activation_button_mask != 0)
    }

    // Keep a custom value between its two real neighbours. A first left/right
    // press must not jump to the start of the list or skip the nearest preset.
    fn numeric_options(values: &[(f32, &str)], current: f32, unit: &str) -> Vec<(f32, String)> {
        let mut options = values.iter().map(|&(value, label)| (value, label.to_owned())).collect::<Vec<_>>();
        let index = options.partition_point(|(value, _)| *value < current);
        if options.get(index).is_none_or(|(v, _)| *v != current) {
            options.insert(index, (current, format!("{current}{unit}")));
        }
        options
    }

    fn draft_id() -> Id { Id::new("odin-game-gyro-draft") }

    #[derive(Debug, PartialEq)]
    enum Intent { StoreDraft, Disable, Enable(GyroConfig) }

    impl Editor {
        fn read(ctx: &Context, scope: Scope, live: Option<GyroConfig>,
            defaults: impl FnOnce() -> GyroConfig) -> Self {
            // A remembered draft can never arm output, including after a client revocation.
            let config = live.or_else(|| ctx.data(|data| data.get_temp::<Self>(draft_id()))
                .filter(|old| old.scope == scope).map(|old| old.config))
                .unwrap_or_else(|| seed(defaults()));
            Self { scope, config, armed: live.is_some() }
        }

        fn key(self, field: &str) -> String {
            format!("ctrl-odin-gyro-{field}-{:x}", Id::new(self.scope).value())
        }

        fn retire_tuning_input(self, bp: &mut BigPicture, ctx: &Context, visit: BiasVisit, card: BiasCard) {
            if !self.armed || card.tuning_reason().is_none() { return; }
            let Some(button) = card.button() else { return; };
            let ids = ["activation", "button", "gain", "deadzone"]
                .map(|field| controller::controller_calibration_row_id(&self.key(field)));
            let owns = |id| ids.contains(&id);
            let opened = bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)|
                origin.section == CONTROLLER && owns(origin.row));
            if opened { let _ = bp.settings.listed_dropdown.close(ctx); }
            if opened || bp.focus.current.is_some_and(owns) || bp.settings.last_focus.is_some_and(owns)
                || bp.settings.pending_step.is_some_and(|(id, _)| owns(id))
            {
                // A prior dropdown/touch or pending directional step cannot
                // reappear after the real calibration expires or is cleared.
                bp.focus.take_press();
                bp.focus.suppress_drawer_pointer();
                bp.settings.pending_step = None;
                controller::focus_device_detail(bp, &visit.key(button), None);
            }
        }

        fn intent(self, edit: Option<GyroConfig>) -> Intent {
            match (self.armed, edit) {
                (false, Some(_)) => Intent::StoreDraft,
                (true, None) => Intent::Disable,
                (true, Some(config)) if !valid(config) => Intent::Disable,
                (_, config) => Intent::Enable(config.unwrap_or(self.config)),
            }
        }

        fn choice<T: 'static + Copy + PartialEq, S: Into<String>>(
            self, field: &str, label: &str, current: T, shown: String,
            options: Vec<(T, S)>, apply: fn(&mut GyroConfig, T), blocked: Option<&str>,
        ) -> Row {
            if let Some(reason) = blocked {
                // Preserve the real choice value/shape and explanation.
                // Retire the old keyed dropdown and admit no new step/menu.
                return choice(self.key(&format!("{field}-calibration-owned")), label, reason, shown, true, true,
                    super::super::step_act(|_, _, _, _| {}));
            }
            let selected = options.iter().position(|&(v, _)| v == current);
            let armed = self.armed;
            let (values, entries): (Vec<T>, Vec<(String, String)>) = options.into_iter().enumerate()
                .map(|(i, (value, name))| (value, (format!("{field}-{armed}-{i}"), name.into()))).unzip();
            choice(self.key(field), label, "", shown, selected == Some(0),
                selected == Some(values.len() - 1),
                keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
                    let index = match change {
                        ChoiceChange::Pick(i) => i,
                        ChoiceChange::Step(_) => change.index(values.len(), selected.unwrap_or(0)),
                    };
                    if let Some(&next) = values.get(index) && next != current {
                        let mut config = self.config;
                        apply(&mut config, next);
                        self.dispatch(bp, f, ctx, Some(config));
                    }
                }))
        }

        fn rows(self, available: bool, bias: BiasCard) -> Vec<Row> {
            let cfg = self.config;
            let blocked = if self.armed { bias.tuning_reason() } else { None };
            let note = if !available { t!("Input unavailable") }
                else if !valid(cfg) { t!("No activation button is assigned.") }
                else { t!("Only for this game session. Mouse input requires the game to be in the foreground.") };
            let mut rows = vec![
                toggle_enabled(self.key(if self.armed { "disable" } else { "enable" }), t!("Odin gyro as mouse"), note,
                    self.armed, self.armed || (available && valid(cfg)),
                    act(move |bp, f, ctx| self.dispatch(bp, f, ctx, None))),
                self.choice("activation", t!("Gyro activation"), cfg.activation,
                    gyro_activation_name(cfg.activation).to_owned(),
                    MODES.into_iter().map(|m| (m, gyro_activation_name(m))).collect(),
                    |cfg, mode| cfg.activation = mode, blocked),
            ];
            if cfg.activation.requires_button() {
                let opts = buttons();
                let label = opts[gyro_activation_button_index(&opts, cfg.activation_button_mask)].1;
                rows.push(self.choice("button", gyro_activation_name(cfg.activation), cfg.activation_button_mask,
                    label.to_owned(), opts, |cfg, mask| cfg.activation_button_mask = mask, blocked));
            }
            rows.push(self.choice("gain", t!("Gyro sensitivity"), cfg.sensitivity,
                format!("{}×", cfg.sensitivity), numeric_options(&SENSITIVITY, cfg.sensitivity, "×"), |cfg, v| cfg.sensitivity = v, blocked));
            rows.push(self.choice("deadzone", t!("Gyro deadzone"), cfg.deadzone_deg_s,
                format!("{} °/s", cfg.deadzone_deg_s), numeric_options(&DEADZONE, cfg.deadzone_deg_s, " °/s"), |cfg, v| cfg.deadzone_deg_s = v, blocked));
            rows
        }

        fn rows_for_managed_output(self, capability: GyroOutputCapability, bias: BiasCard) -> Vec<Row> {
            // Do not equate availability of a different native pad or a
            // saved gyro preference with a writer for this managed reader.
            let relative=capability==GyroOutputCapability::RelativeOnly;
            let mut rows=self.rows(relative,bias);
            // A readout, not a disabled/fake configurable right-stick mode.
            // The existing explicit mouse toggle retains its original scope.
            rows.push(Row::Info {
                label:t!("As Right Stick").into(),
                value:if relative {t!("Native virtual pad only; saved mode does not confirm game output.")}
                    else {t!("Input unavailable")}.into(),
            });
            rows
        }

        fn dispatch(self, bp: &mut BigPicture, f: &mut Frame, ctx: &Context, edit: Option<GyroConfig>) {
            use client::pads::{gyro_config, odin_gyro_game_available, odin_gyro_game_disable,
                odin_gyro_game_enable, odin_gyro_game_enabled};
            ctx.request_repaint();
            if action_scope(bp, f, ctx) != Some(self.scope) { return; }
            let Scope { generation, game, .. } = self.scope;
            let now = odin_gyro_game_enabled(generation, game);
            if Self::read(ctx, self.scope, now, gyro_config) != self { return; }
            if self.armed && edit.is_some()
                && let Some(reason) = BiasCard::read(true, || game_bias(self.scope, BiasAction::Inspect)).tuning_reason()
            {
                // An old choice or popup cannot silently retire the current
                // request. The explicit disable/cancel/clear path is separate.
                f.actions.push(Action::Toast(reason.into()));
                return;
            }
            let config = edit.unwrap_or(self.config);
            match self.intent(edit) {
                Intent::StoreDraft => {}
                Intent::Disable => odin_gyro_game_disable(),
                Intent::Enable(cfg) => {
                    if !valid(cfg) || !odin_gyro_game_available(generation, game)
                        || !odin_gyro_game_enable(generation, game, cfg)
                        || odin_gyro_game_enabled(generation, game) != Some(cfg)
                    {
                        // The backend may have observed Start between the
                        // above Inspect and the locked configuration change.
                        let reason = if self.armed && edit.is_some() {
                            BiasCard::read(true, || game_bias(self.scope, BiasAction::Inspect)).tuning_reason()
                        } else { None };
                        f.actions.push(Action::Toast(reason.unwrap_or(t!("Odin gyro could not be enabled for this game.")).into()));
                        return;
                    }
                }
            }
            // A spontaneous revocation retires the old widget. Only an
            // explicit toggle moves focus to its verified inverse.
            if edit.is_none() && odin_gyro_game_enabled(generation, game).is_some() != self.armed {
                let key = self.key(if self.armed { "enable" } else { "disable" });
                super::super::controller::focus_device_detail(bp, &key, None);
            }
            ctx.data_mut(|data| data.insert_temp(draft_id(), Self { config, armed: false, ..self }));
        }
    }

    fn surface_visit(bp: &BigPicture, f: &Frame) -> Option<Visit> {
        if !client::STANDALONE_ARM || !bp.active || bp.page() != Page::Settings
            || bp.settings.section != CONTROLLER || !bp.is_steam_skin()
            || bp.settings.controller_hub.is_some() || bp.settings.controller_calibration_parent.is_some()
            || bp.settings.input_test.is_some() || bp.settings.gap18_advanced_parent.is_some()
            || f.app.state.launching.is_some() { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if f.app.resume.as_ref().is_some_and(|monitor| monitor.has_pending()) {
                return None;
            }
            crate::bigpicture::quick_access::ManagedHudSession::current(f.app, bp.playback)?;
        }
        let cfg = client::controller_settings();
        if !cfg.families.generic || !cfg.calibration.gyro_enabled { return None; }
        let state = &f.app.state;
        let id = state.playing.filter(|&id| id != 0 && bp.playback == Playback::Steam(id))?;
        Some(Visit { game: (state.steam_id, state.launch_epoch, id, state.playing_revision),
            epochs: f.app.qam_identity_epochs(), wake: super::super::system::current_wake_epoch() })
    }

    fn observed_reader(ctx: &Context) -> (bool, Option<u64>) {
        ctx.request_repaint_after(Duration::from_millis(150));
        // Existing managed-source discovery only. The activity test's
        // explicit sample and calibration paths own TEST_REQUEST separately.
        let identified = client::pads::odin_gyro_status().is_some();
        (identified, client::pads::odin_gyro_generation().filter(|g| *g != 0))
    }

    fn action_scope(bp: &BigPicture, f: &Frame, ctx: &Context) -> Option<Scope> {
        if !crate::bigpicture::handoff::focused(ctx) || ctx.will_discard()
            || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open()
            || bp.pin_modal_open() || bp.is_lock_screen_active()
            || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
            || bp.launch_dialog || bp.guide_chord_sheet
            || bp.settings.eject_confirm.is_some() || bp.settings.signout_guard.is_some()
            || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        {
            return None;
        }
        let visit = surface_visit(bp, f)?;
        Some(visit.scope(client::pads::odin_gyro_generation().filter(|g| *g != 0)?))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(in crate::bigpicture::settings) fn insert(bp: &mut BigPicture, f: &Frame, ctx: &Context, rows: &mut Vec<Row>) {
        let visit_key = Id::new("odin-game-gyro-observed-visit");
        let Some(visit) = surface_visit(bp, f) else {
            ctx.data_mut(|data| data.remove::<Visit>(visit_key));
            return;
        };
        let Some(at) = rows.iter().position(|row| matches!(row, Row::Choice { key, .. } if key == "ctrl-gyro-sens"))
            else { return; };
        let (identified, generation) = observed_reader(ctx);
        let previous = ctx.data(|data| data.get_temp::<Visit>(visit_key));
        let route = game_motion_route(visit, previous, identified, generation);
        let Some(scoped) = game_motion_rows(route, |generation| {
            let scope = visit.scope(generation);
            let live = client::pads::odin_gyro_game_enabled(scope.generation, scope.game);
            let capability=client::pads::odin_gyro_game_output_capability(scope.generation,scope.game);
            // Read each render from the exact running game. Never retain an
            // Applied result when reopening settings revokes foreground.
            let card = BiasCard::read(live.is_some(), || game_bias(scope, BiasAction::Inspect));
            let editor = Editor::read(ctx, scope, live, client::pads::gyro_config);
            let visit = BiasVisit { scope, page_epoch: bp.page_focus_epoch };
            editor.retire_tuning_input(bp, ctx, visit, card);
            let mut scoped = editor.rows_for_managed_output(capability, card);
            if let Some(button) = visit.insert_controls(&mut scoped, card)
                && let Some(key) = visit.focus_successor(bp.focus.current, button)
            {
                controller::focus_device_detail(bp, &key, None);
            }
            scoped
        }) else {
            ctx.data_mut(|data| data.remove::<Visit>(visit_key));
            return;
        };
        ctx.data_mut(|data| data.insert_temp(visit_key, visit));
        // A retired reader must not restore a global gain control in a
        // current dedicated game visit. Unrelated controllers keep that row.
        rows.splice(at..=at, scoped);
    }

    #[test]
    fn w52_odin_game_gyro_retirement_keeps_read_only_game_status_not_global_gain() {
        let visit = Visit { game: (1, 2, 3, 4), epochs: (6, 7), wake: 8 };
        let other_visits = [
            Visit { game: (9, 2, 3, 4), ..visit },
            Visit { game: (1, 2, 3, 9), ..visit },
            Visit { epochs: (6, 10), ..visit },
            Visit { wake: 11, ..visit },
        ];
        let native = game_motion_route(visit, None, true, Some(5));
        assert_eq!(native, GameMotionRoute::Native(5));
        let rows = game_motion_rows(native, |generation| {
            assert_eq!(generation, 5);
            let scope = visit.scope(generation);
            let mut rows = Editor::read(&Context::default(), scope, None, GyroConfig::default).rows(true, BiasCard::Disarmed);
            let view = BiasVisit { scope, page_epoch: 9 };
            assert_eq!(view.insert_controls(&mut rows, BiasCard::Disarmed), None);
            rows
        }).unwrap();
        assert!(matches!(&rows[0], Row::Toggle { on: false, .. }));
        assert!(matches!(&rows[1], Row::Info { label, value }
            if label == t!("Gyro calibration")
                && value == t!("Enable Odin gyro as mouse for this game first.")));
        assert!(rows.iter().any(|row| matches!(row, Row::Choice { key, .. }
            if key.starts_with("ctrl-odin-gyro-gain-"))));
        assert!(rows.iter().any(|row| matches!(row, Row::Choice { key, .. }
            if key.starts_with("ctrl-odin-gyro-deadzone-"))));

        for (previous, identified, generation) in [
            (Some(visit), false, None), (None, true, None), (Some(visit), false, Some(0)),
        ] {
            let route = game_motion_route(visit, previous, identified, generation);
            assert_eq!(route, GameMotionRoute::Withdrawn);
            let rows = game_motion_rows(route, |_| panic!("withdrawn motion has no editor")).unwrap();
            assert!(matches!(rows.as_slice(), [Row::Info { value, .. }, Row::Info { value: reason, .. }]
                if value == t!("Input unavailable") && reason == t!("Gyro calibration is unavailable.")));
        }
        for other in other_visits {
            let route = game_motion_route(other, Some(visit), false, None);
            assert_eq!(route, GameMotionRoute::Unrelated);
            assert!(game_motion_rows(route, |_| panic!("unrelated settings are untouched")).is_none());
        }
    }

    #[cfg(test)]
    fn bias_visit() -> BiasVisit {
        BiasVisit {
            scope: Scope { game: (1, 2, 3, 4), generation: 5, epochs: (6, 7), wake: 8 },
            page_epoch: 9,
        }
    }

    #[test]
    fn w52_odin_game_bias_inspect_projects_only_current_provider_state() {
        let applied = BiasState::Applied { offset_deg_s: [0.25, -0.5, 0.75] };
        assert_eq!(BiasCard::read(false, || panic!("unarmed route must not query game bias")), BiasCard::Disarmed);
        for (receipt, button) in [
            (None, None),
            (Some(BiasState::Idle), Some(BiasButton::Start)),
            (Some(BiasState::Waiting), Some(BiasButton::Cancel)),
            (Some(BiasState::Moving), Some(BiasButton::Cancel)),
            (Some(BiasState::Sampling { collected: 24, target: 120 }), Some(BiasButton::Cancel)),
            (Some(applied), Some(BiasButton::Clear)),
            (Some(BiasState::Applied { offset_deg_s: [f32::NAN, 0.0, 0.0] }), None),
            (Some(BiasState::Sampling { collected: 24, target: 0 }), None),
        ] {
            assert_eq!(BiasCard::read(true, || receipt).button(), button);
        }
        assert!(matches!(BiasCard::read(true, || Some(applied)).status_row(), Row::Info { value, .. }
            if value.contains(t!("Applied to the foreground game")) && value.contains("+0.25, -0.50, +0.75")));
        // New paint on the original page after focus revocation is provider
        // Idle, never the recorded Applied value or a local estimator.
        assert!(matches!(BiasCard::read(true, || Some(BiasState::Idle)).status_row(), Row::Info { value, .. }
            if value == t!("No gyro bias is applied to this game.")));
    }

    #[test]
    fn w52_odin_game_bias_explicit_action_rechecks_scope_and_live_phase() {
        let visit = bias_visit();
        let scope = visit.scope;
        for replacement in [
            None,
            Some(BiasVisit { page_epoch: 12, ..visit }),
            Some(BiasVisit { scope: Scope { game: (9, 2, 3, 4), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { game: (1, 2, 9, 4), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { game: (1, 9, 3, 4), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { game: (1, 2, 3, 9), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { generation: 9, ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { epochs: (9, 7), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { epochs: (6, 9), ..scope }, ..visit }),
            Some(BiasVisit { scope: Scope { wake: 9, ..scope }, ..visit }),
        ] {
            for button in [BiasButton::Start, BiasButton::Cancel, BiasButton::Clear] {
                assert!(!visit.invoke(replacement, button, |_, _| panic!("retired scope touched provider")));
            }
        }

        let mut state = Some(BiasState::Idle);
        let mut calls = Vec::new();
        let mut call = |actual, action| {
            assert_eq!(actual, scope);
            calls.push(action);
            match action {
                BiasAction::Inspect => {}
                BiasAction::Start => state = Some(BiasState::Waiting),
                BiasAction::Cancel | BiasAction::Clear => state = Some(BiasState::Idle),
            }
            state
        };
        assert!(visit.invoke(Some(visit), BiasButton::Start, &mut call));
        assert!(!visit.invoke(Some(visit), BiasButton::Start, &mut call)); // no renewal
        assert!(!visit.invoke(Some(visit), BiasButton::Clear, &mut call)); // still waiting
        assert!(visit.invoke(Some(visit), BiasButton::Cancel, &mut call));
        assert_eq!(calls, [BiasAction::Inspect, BiasAction::Start, BiasAction::Inspect,
            BiasAction::Inspect, BiasAction::Inspect, BiasAction::Cancel]);

        let mut applied = Some(BiasState::Applied { offset_deg_s: [0.1, 0.2, 0.3] });
        assert!(visit.invoke(Some(visit), BiasButton::Clear, |actual, action| {
            assert_eq!(actual, scope);
            if action == BiasAction::Clear { applied = Some(BiasState::Idle); }
            applied
        }));
        let mut seen = Vec::new();
        assert!(!visit.invoke(Some(visit), BiasButton::Cancel, |_, action| {
            seen.push(action);
            None
        }));
        assert_eq!(seen, [BiasAction::Inspect]); // foreground / source was withdrawn
    }

    #[test]
    fn w52_odin_game_bias_focus_follows_verified_action_only_within_same_visit() {
        let visit = bias_visit();
        let editor = Editor::read(&Context::default(), visit.scope, Some(GyroConfig::default()), || panic!("live tuning used"));
        for (state, control) in [
            (BiasState::Idle, BiasButton::Start),
            (BiasState::Waiting, BiasButton::Cancel),
            (BiasState::Applied { offset_deg_s: [0.1, 0.2, 0.3] }, BiasButton::Clear),
        ] {
            let mut rows = editor.rows(true, BiasCard::Current(state));
            assert_eq!(visit.insert_controls(&mut rows, BiasCard::Current(state)), Some(control));
            assert!(matches!(&rows[1], Row::Button { key, .. } if *key == visit.key(control)));
            assert!(matches!(&rows[2], Row::Info { label, .. } if label == t!("Gyro calibration")));
        }
        let mut rows = editor.rows(true, BiasCard::Unavailable);
        assert_eq!(visit.insert_controls(&mut rows, BiasCard::Unavailable), None);
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == t!("Gyro calibration is unavailable.")));
        for (old, next) in [
            (BiasButton::Start, BiasButton::Cancel),
            (BiasButton::Cancel, BiasButton::Start),
            (BiasButton::Cancel, BiasButton::Clear),
            (BiasButton::Clear, BiasButton::Start),
        ] {
            assert_ne!(visit.focus_id(old), visit.focus_id(next));
            assert_eq!(visit.focus_successor(Some(visit.focus_id(old)), next), Some(visit.key(next)));
            assert_eq!(visit.focus_successor(Some(visit.focus_id(next)), next), None);
        }
        for other in [
            BiasVisit { page_epoch: 10, ..visit },
            BiasVisit { scope: Scope { generation: 10, ..visit.scope }, ..visit },
            BiasVisit { scope: Scope { epochs: (10, 7), ..visit.scope }, ..visit },
        ] {
            assert_eq!(other.focus_successor(Some(visit.focus_id(BiasButton::Cancel)), BiasButton::Start), None);
        }
        assert_eq!(visit.focus_successor(Some(Id::new("unrelated-row")), BiasButton::Clear), None);
    }

    #[test]
    fn w52_game_gyro_tuning_rows_keep_confirmed_values_and_explicit_calibration_control() {
        let scope = Scope { game: (1, 2, 3, 4), generation: 5, epochs: (6, 7), wake: 8 };
        let config = seed(GyroConfig::default());
        let editor = Editor::read(&Context::default(), scope, Some(config), || panic!("live confirmed config"));
        let visit = BiasVisit { scope, page_epoch: 9 };
        for (state, button) in [
            (BiasState::Waiting, BiasButton::Cancel),
            (BiasState::Moving, BiasButton::Cancel),
            (BiasState::Sampling { collected: 2, target: 10 }, BiasButton::Cancel),
            (BiasState::Applied { offset_deg_s: [0.0; 3] }, BiasButton::Clear),
        ] {
            let card = BiasCard::Current(state);
            let mut rows = editor.rows(true, card);
            let reason = card.tuning_reason().expect("active calibration owns tuning");
            for field in ["gain", "deadzone"] {
                let expected = if field == "gain" { format!("{}×", config.sensitivity) }
                    else { format!("{} °/s", config.deadzone_deg_s) };
                assert!(rows.iter().any(|row| matches!(row, Row::Choice {
                    key, note, at_start: true, at_end: true, value, step, ..
                } if key == &editor.key(&format!("{field}-calibration-owned")) && note.as_str() == reason
                    && value == &expected && step.menu.is_none())));
                assert!(!rows.iter().any(|row| matches!(row, Row::Choice {key, ..} if key == &editor.key(field))));
            }
            assert_eq!(visit.insert_controls(&mut rows, card), Some(button));
            assert!(matches!(rows[0], Row::Toggle { enabled: true, on: true, .. }));
        }
        let idle = editor.rows(true, BiasCard::Current(BiasState::Idle));
        assert!(idle.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == &editor.key("gain"))));
        assert!(BiasCard::Unavailable.tuning_reason().is_none(),
            "unavailable calibration cannot permanently disable normal tuning");
    }

    #[test]
    fn w52_odin_managed_game_route_explains_missing_right_stick_without_enabling_it() {
        use GyroOutputCapability as Cap;
        let scope=Scope{game:(1,2,3,4),generation:5,epochs:(6,7),wake:8};
        let cfg=seed(GyroConfig::default());
        assert!(valid(cfg));
        let ctx=Context::default();
        let editor=Editor::read(&ctx,scope,None,||cfg);
        for (cap,enabled,reason) in [
            (Cap::RelativeOnly,true,t!("Native virtual pad only; saved mode does not confirm game output.")),
            (Cap::Unavailable,false,t!("Input unavailable")),
            // NativePad belongs to a different, independently bound producer.
            (Cap::NativePad,false,t!("Input unavailable")),
        ] {
            let rows=editor.rows_for_managed_output(cap,BiasCard::Disarmed);
            assert!(matches!(&rows[0],Row::Toggle{enabled:actual,on:false,..} if *actual==enabled));
            assert!(matches!(rows.last(),Some(Row::Info{label,value})
                if label==t!("As Right Stick") && value==reason));
            assert!(!rows.iter().any(|row|matches!(row,Row::Choice{label,..} if label==t!("As Right Stick"))));
        }
        let armed=Editor::read(&ctx,scope,Some(cfg),||panic!("live receipt"));
        let revoked=armed.rows_for_managed_output(Cap::Unavailable,BiasCard::Current(BiasState::Idle));
        // Explicit disable remains possible when the current route vanishes.
        assert!(matches!(revoked[0],Row::Toggle{enabled:true,on:true,..}));
        assert_eq!(editor.config,cfg);
    }

    #[test]
    fn w52_odin_game_gyro_draft_is_not_a_grant_and_cannot_cross_connections_or_launches() {
        let ctx = Context::default();
        let scope = Scope { game: (1, 2, 3, 4), generation: 5, epochs: (6, 7), wake: 8 };
        let defaults = GyroConfig { behavior: GyroBehavior::AsRightStick, activation: GyroActivation::StickTouch,
            ..Default::default() };
        let editor = Editor::read(&ctx, scope, None, || defaults);
        assert_eq!(editor.config.behavior, GyroBehavior::AsMouse);
        assert_eq!(editor.config.activation, GyroActivation::ButtonHold);
        assert!(!valid(editor.config));
        assert!(matches!(editor.rows(true, BiasCard::Disarmed)[0], Row::Toggle { enabled: false, on: false, .. }));
        let edited = GyroConfig { activation_button_mask: 0x100, sensitivity: 1.1,
            deadzone_deg_s: 4.0, ..editor.config };
        assert_eq!(editor.intent(Some(edited)), Intent::StoreDraft);
        assert!(valid(edited));
        let live = Editor::read(&ctx, scope, Some(edited), || panic!("live wins"));
        assert_eq!(live.intent(None), Intent::Disable);
        assert_eq!(live.intent(Some(editor.config)), Intent::Disable);
        assert!(matches!(live.rows(false, BiasCard::Current(BiasState::Idle))[0], Row::Toggle { enabled: true, on: true, .. }));
        ctx.data_mut(|d| d.insert_temp(draft_id(), live));
        let revoked = Editor::read(&ctx, scope, None, || panic!("keep tuning only"));
        assert!(!revoked.armed);
        assert_eq!(revoked.intent(None), Intent::Enable(edited));
        assert!(matches!(revoked.rows(false, BiasCard::Disarmed)[0], Row::Toggle { enabled: false, on: false, .. }));
        for other in [
            Scope { generation: 9, ..scope }, Scope { game: (1, 2, 3, 10), ..scope },
            Scope { game: (11, 2, 3, 4), ..scope }, Scope { game: (1, 11, 3, 4), ..scope },
            Scope { game: (1, 2, 11, 4), ..scope }, Scope { epochs: (12, 7), ..scope },
            Scope { epochs: (6, 12), ..scope },
            Scope { wake: 13, ..scope },
        ] {
            let next = Editor::read(&ctx, other, None, || defaults);
            assert_eq!(next.config, editor.config);
            assert!(!next.armed);
            assert!(matches!(next.rows(true, BiasCard::Disarmed)[0],
                Row::Toggle { enabled: false, on: false, .. }));
            assert_ne!(next.key("activation"), live.key("activation"));
        }
        let rows = live.rows(true, BiasCard::Current(BiasState::Idle));
        // The managed reader supports Released only with a bound physical
        // button, in addition to the original four modes. Assert the offered
        // identities and selection, not just a count.
        let expected = [
            GyroActivation::AlwaysOn, GyroActivation::LeftTriggerPull,
            GyroActivation::RightTriggerPull, GyroActivation::ButtonHold,
            GyroActivation::ButtonNotHeld,
        ];
        let Row::Choice { step, .. } = &rows[1] else { panic!("activation selector") };
        let menu = step.menu.as_ref().unwrap();
        let actual: Vec<_> = menu.entries.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(actual, expected.map(gyro_activation_name));
        assert_eq!(menu.selected, Some(3)); // this live configuration is ButtonHold
        for (row, count) in rows[1..].iter().zip([expected.len(), 7, 12, 12]) {
            let Row::Choice { step, .. } = row else { panic!("expected a selector") };
            let menu = step.menu.as_ref().unwrap();
            assert_eq!(menu.entries.len(), count);
            assert!(menu.selected.is_some());
        }
        assert_eq!(rows.len(), 5);
        let gain = numeric_options(&SENSITIVITY, edited.sensitivity, "×");
        assert_eq!([gain[4].0, gain[5].0, gain[6].0], [1.0, 1.1, 1.25]);
        for mode in [GyroActivation::ButtonHold, GyroActivation::ButtonNotHeld] {
            let button_mode = GyroConfig { activation: mode, ..edited };
            assert!(valid(button_mode));
            assert_eq!(revoked.intent(Some(button_mode)), Intent::StoreDraft);
            for mask in [0, 1, 0x10, 0x40, 0x300, 0xffff] {
                assert!(!valid(GyroConfig { activation_button_mask: mask, ..button_mode }));
            }
        }
        assert!(!valid(GyroConfig { activation: GyroActivation::BackPaddle, ..edited }));
    }
}

fn gyro_mapping_rows_for_capabilities(cfg: GyroConfig, save_failed: bool,
    caps:GyroActivationCapabilities,receipt:Option<GyroActivationReceipt>) -> Vec<Row> {
    // Do not display a desired value optimistically. Render the active
    // configuration returned by gyro_config(), with the actual error state.
    let cfg = cfg.clamped();
    let modes=gyro_activation_modes(cfg.activation,caps);
    let mode=modes.iter().position(|item|*item==cfg.activation);
    let mode_note=gyro_activation_note(cfg,save_failed,caps);
    let mode_entries=modes.iter().map(|item|{
        let key=GYRO_ACTIVATIONS.iter().position(|m|m==item).unwrap_or(0);
        (format!("gyro-activation-{key}"),gyro_activation_name(*item).to_owned())
    }).collect::<Vec<_>>();
    let sensitivity = SENSITIVITY.iter().position(|(value, _)| *value == cfg.sensitivity);
    let deadzone = DEADZONE.iter().position(|(value, _)| *value == cfg.deadzone_deg_s);
    let button_receipt=receipt.clone();
    let mut rows = vec![
        choice("ctrl-gyro-activation", t!("Gyro activation"), &mode_note,
            gyro_activation_name(cfg.activation).to_owned(), mode == Some(0), mode == Some(modes.len() - 1),
            keyed_menu_step(mode_entries, mode, move |_, _, ctx, change| {
                let mut live=client::pads::gyro_config();
                if live.activation==cfg.activation {
                    if let Some(target)=gyro_activation_pick(live.activation,&modes,change) {
                        // The receipt is for one connection generation. An
                        // old popup cannot use a newly attached same-model
                        // device. Unknown capability cannot authorize a new
                        // hardware-specific global preference.
                        let hardware_specific=matches!(target,GyroActivation::StickTouch|GyroActivation::BackPaddle|GyroActivation::ButtonNotHeld);
                        let allowed=receipt.as_ref().map_or(!hardware_specific,|r|r.allows_now(target));
                        if allowed && caps.for_mode(target)==GyroActivationCapability::Supported {
                            live.activation=target;
                            save_gyro_mapping(live);
                        }
                    }
                }
                ctx.request_repaint();
            })),
    ];
    if cfg.activation.requires_button() {
        rows.push(gyro_activation_button_row(cfg,save_failed,button_receipt));
    }
    rows.extend([
        choice("ctrl-gyro-sensitivity", t!("Gyro sensitivity"), "", format!("{}×", cfg.sensitivity),
            sensitivity == Some(0), sensitivity == Some(SENSITIVITY.len() - 1),
            menu_step(SENSITIVITY.into_iter().map(|(_, label)| label), sensitivity, |_, _, _, change| {
                update_gyro_mapping(|config| {
                    let from = nearest_gyro_setting(config.sensitivity, &SENSITIVITY);
                    config.sensitivity = SENSITIVITY[change.index(SENSITIVITY.len(), from)].0;
                });
            })),
        choice("ctrl-gyro-deadzone", t!("Gyro deadzone"), "", format!("{} °/s", cfg.deadzone_deg_s),
            deadzone == Some(0), deadzone == Some(DEADZONE.len() - 1),
            menu_step(DEADZONE.into_iter().map(|(_, label)| label), deadzone, |_, _, _, change| {
                update_gyro_mapping(|config| {
                    let from = nearest_gyro_setting(config.deadzone_deg_s, &DEADZONE);
                    config.deadzone_deg_s = DEADZONE[change.index(DEADZONE.len(), from)].0;
                });
            })),
    ]);
    rows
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
    #[cfg(test)]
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

    // Only the read-only key and tested-history use the paired physical click.
    // Probe chords, Back handling and the game/raw button mask retain their semantics.
    fn observed(live: &LiveInput) -> Self {
        let mut bits = Self::from_live(live);
        if live.pad_test.paired_click { bits.0 |= Self::TOUCH; }
        bits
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
    // The rounded display sample must never advertise authority for its values.
    v.raw_gyro_report = None;
    v.pad_test.axes = [None; 6]; // only the original, unrounded analog projection carries this proof
    v.fallback_quicktest = None; // rounded display values are not producer evidence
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeReceipt {
    NoEndpoint, Disabled, Unverified, Feedback(client::pads::haptics::PulseFeedback),
}

impl ProbeReceipt {
    fn observed(endpoint: bool, enabled: bool, feedback: Option<client::pads::haptics::PulseFeedback>) -> Self {
        if !endpoint { Self::NoEndpoint } else if !enabled { Self::Disabled }
        else { feedback.map(Self::Feedback).unwrap_or(Self::Unverified) }
    }

    pub(super) fn label(self) -> &'static str {
        use client::pads::haptics::PulseFeedback::*;
        match self {
            Self::NoEndpoint => t!("No vibration endpoint detected"),
            Self::Disabled => t!("Off"),
            Self::Unverified => t!("Not verified"),
            Self::Feedback(Requested) => t!("Pulse requested"),
            Self::Feedback(DriverAccepted) => t!("Driver accepted the pulse; confirm vibration by touch."),
            Self::Feedback(NotDelivered) => t!("Pulse not delivered"),
        }
    }
}

// Settings identify and the full input-test visit never borrow each
// other's receipt. Cloning a view copies the ticket, not queue ownership.
#[derive(Clone, PartialEq, Eq)]
enum ProbeTicket {
    Reader(Arc<client::pads::haptics::DiagnosticPulseTicket>),
    #[cfg(test)]
    Recorded,
}

impl ProbeTicket {
    fn requested_at(&self, _fallback: Instant) -> Instant {
        match self {
            Self::Reader(ticket) => ticket.requested_at(),
            #[cfg(test)]
            Self::Recorded => _fallback,
        }
    }

    fn feedback(&self, now: Instant) -> Option<client::pads::haptics::PulseFeedback> {
        match self {
            Self::Reader(ticket) => ticket.feedback(now),
            #[cfg(test)]
            Self::Recorded => None,
        }
    }

    fn retire(&self) {
        match self {
            Self::Reader(ticket) => ticket.retire(),
            #[cfg(test)]
            Self::Recorded => {},
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct ProbeAddress {
    pad: Device,
    transport: client::ConnectionKind,
    generation: Option<u32>,
}

// Anonymous routes have no generation. Once the backend has identified an
// instance, never fall back to its reusable name/id when that proof is lost.
fn reader_generation(id: &str) -> Option<u32> {
    client::ActionSetSummary::input_action_device_generation(id).filter(|g| *g != 0)
}

// Neither wizard may adopt a newly materialized generation on a reusable
// ID. A generic observer may still discover its original generation.
fn wizard_generation_current(host: Option<TestOrigin>, expected: Option<u32>, current: Option<u32>) -> bool {
    if host.is_some_and(TestOrigin::pins_instance) { expected == current }
    else { expected.is_none_or(|generation| current == Some(generation)) }
}

fn wizard_disconnect_exit(read_only:bool,host:Option<TestOrigin>,disconnected:bool)->bool {
    disconnected && (read_only || host==Some(TestOrigin::WizardGyro))
}

fn same_gyro_controller(presented: &View, current: &View) -> bool {
    current.host == presented.host && !presented.disconnected && !current.disconnected
        && presented.generation == current.generation && presented.transport == current.transport
        && presented.bound.as_ref().zip(current.bound.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b))
}

fn wizard_gyro_selection_current(presented:&View,current:&View)->bool{
    if presented.host!=Some(TestOrigin::WizardGyro){return true;}
    same_gyro_controller(presented, current)
        && presented.gyro_report.zip(current.gyro_report).is_some_and(|(a,b)|a.same_stream(b))
}

fn gyro_interruption(capture: &super::controller_wizard::MotionCapture, now: Instant, replaced: bool) -> MotionFailure {
    if replaced { MotionFailure::Lost }
    else { capture.failure_at(now).unwrap_or(MotionFailure::Lost) }
}

impl From<&DetectedController> for ProbeAddress {
    fn from(p: &DetectedController) -> Self {
        Self { pad: Device::from(p), transport: p.connection, generation: reader_generation(&p.id) }
    }
}

impl ProbeAddress {
    fn matches(&self, p: &DetectedController) -> bool {
        self.matches_generation(p, reader_generation(&p.id))
    }

    fn matches_generation(&self, p: &DetectedController, generation: Option<u32>) -> bool {
        self.pad.matches(p) && self.pad.has_gyro == p.has_gyro && self.transport == p.connection
            && self.generation == generation
    }

    fn selected<'a>(&self, pads: &'a [DetectedController]) -> Option<&'a DetectedController> {
        pads.iter().find(|p| self.matches(p) && p.has_rumble && addressable(pads, p)
            && owned_target(&self.pad).is_none_or(profile_allows_probe))
    }

    fn dispatch<T>(&self, pads: &[DetectedController], enabled: bool,
                   send: impl FnOnce(&DetectedController) -> Option<T>) -> Option<T> {
        if !enabled { return None; }
        self.selected(pads).and_then(send)
    }

    fn queue(&self, pad: &DetectedController) -> Option<ProbeTicket> {
        client::pads::haptics::request_diagnostic_pulse(pad, self.generation)
            .map(|ticket| ProbeTicket::Reader(Arc::new(ticket)))
    }

    // Only retain the most recent Settings card ticket in this UI context,
    // never in preferences and never in the full input test.
    fn receipt_id() -> Id { Id::unique("controller-test-dispatch-sequence") }

    fn tally(&self, ctx: &Context) -> ProbeTally {
        ctx.data(|d| d.get_temp::<(Self, ProbeTally)>(Self::receipt_id()))
            .filter(|(bound, _)| bound == self && self.generation == reader_generation(&self.pad.id))
            .map(|(_, tally)| tally).unwrap_or_default()
    }

    fn request_with(&self, ctx: &Context, now: Instant, pads: &[DetectedController],
        enabled: bool, send: impl FnOnce(&DetectedController) -> Option<ProbeTicket>,
    ) -> Option<ProbeTally> {
        let mut tally = self.tally(ctx);
        if !probe_ready(false, false, true, enabled, tally.last, now) { return None; }
        let ticket = self.dispatch(pads, enabled, send)?;
        let now = ticket.requested_at(now);
        tally.interval_ms = tally.last.map(|prev| now.saturating_duration_since(prev).as_millis());
        tally.count = tally.count.saturating_add(1);
        tally.last = Some(now);
        tally.ticket = Some(ticket);
        Self::clear(ctx); // retire exactly the earlier Settings-card ticket only
        ctx.data_mut(|d| d.insert_temp(Self::receipt_id(), (self.clone(), tally.clone())));
        ctx.request_repaint();
        Some(tally)
    }

    fn request_test(&self) -> Option<ProbeTicket> {
        let snapshot = client::poll_controllers();
        self.dispatch(&snapshot.controllers, true, |pad| self.queue(pad))
    }

    pub(super) fn request(&self, ctx: &Context) -> bool {
        let snapshot = client::poll_controllers();
        self.request_with(ctx, Instant::now(), &snapshot.controllers, true, |pad| self.queue(pad)).is_some()
    }

    pub(super) fn annotate(&self, ctx: &Context, label: String) -> String {
        let tally = self.tally(ctx);
        probe_label(label, tally.count, tally.interval_ms)
    }

    pub(super) fn feedback(&self, ctx: &Context) -> Option<client::pads::haptics::PulseFeedback> {
        let now = Instant::now();
        let tally = self.tally(ctx);
        let age = tally.last.map(|at| now.saturating_duration_since(at));
        let feedback = tally.ticket.as_ref().and_then(|ticket| ticket.feedback(now));
        if feedback.is_none() && age.is_some_and(|age| age < PROBE_RECEIPT_TTL)
            && let Some(ticket) = &tally.ticket
        {
            Self::clear_matching(ctx, |address, current| address == self && current.ticket.as_ref() == Some(ticket));
        }
        if let Some(delay) = probe_repaint_after(age, feedback) {
            ctx.request_repaint_after(delay);
        }
        feedback
    }

    pub(super) fn clear(ctx: &Context) {
        Self::clear_matching(ctx, |_, _| true);
    }

    fn clear_matching(ctx: &Context, matches: impl FnOnce(&Self, &ProbeTally) -> bool) {
        let previous = ctx.data_mut(|d| {
            let id = Self::receipt_id();
            let previous = d.get_temp::<(Self, ProbeTally)>(id)
                .filter(|(address, tally)| matches(address, tally))?;
            d.remove::<(Self, ProbeTally)>(id);
            Some(previous)
        });
        if let Some((_, tally)) = previous && let Some(ticket) = tally.ticket {
            ticket.retire();
        }
    }

    pub(super) fn reconcile(ctx: &Context, pads: &[DetectedController]) {
        let previous = ctx.data(|d| d.get_temp::<(Self, ProbeTally)>(Self::receipt_id()));
        if let Some((bound, tally)) = previous
            && !bound.selected(pads).is_some_and(client::pads::haptics::diagnostic_pulse_allowed)
        {
            Self::clear_matching(ctx, |address, current| address == &bound && current.ticket == tally.ticket);
        }
    }
}

#[derive(Clone, Default)]
struct ProbeTally {
    count: u32,
    last: Option<Instant>,
    interval_ms: Option<u128>,
    ticket: Option<ProbeTicket>,
}

fn probe_label(label: String, count: u32, interval_ms: Option<u128>) -> String {
    if count == 0 { return label; }
    match interval_ms {
        Some(ms) => format!("{label} (#{count}) · {ms} ms"),
        None => format!("{label} (#{count})"),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum BackRelease {
    Pending,
    Observed(Instant),
    Disconnected,
}

impl BackRelease {
    fn is_current(self, now: Instant) -> bool {
        match self {
            Self::Pending => false,
            Self::Observed(at) => now.checked_duration_since(at)
                .is_some_and(|age| age < details::MAX_SAMPLE_AGE),
            Self::Disconnected => true,
        }
    }
}

#[derive(Clone, PartialEq)]
struct ButtonExitSource {
    address: Arc<ProbeAddress>,
    back: u16,
    release: BackRelease,
    last_observed_at: Instant,
}

impl ButtonExitSource {
    fn remaining(&self, now: Instant) -> Option<Duration> {
        let age = now.checked_duration_since(self.last_observed_at)?;
        Some(details::MAX_SAMPLE_AGE.saturating_sub(age))
    }

    fn observe(&mut self, pads: &[DetectedController], now: Instant,
               generation: &impl Fn(&str) -> Option<u32>) -> bool {
        if self.release == BackRelease::Disconnected { return false; }
        let mut routes = pads.iter().filter(|pad| !is_sysfs(pad.backend)
            && pad.id.trim() == self.address.pad.id.trim());
        let next = match (routes.next(), routes.next()) {
            (None, _) => BackRelease::Disconnected,
            (Some(_), Some(_)) => BackRelease::Pending,
            (Some(pad), None) => {
                let current = generation(&pad.id);
                let previous = self.address.generation;
                if !self.address.matches_generation(pad, previous)
                    || current.zip(previous).is_some_and(|(a, b)| a != b)
                {
                    BackRelease::Disconnected
                } else if current == previous && addressable(pads, pad) {
                    self.last_observed_at = now;
                    if pad.live.raw_buttons & self.back == 0 {
                        BackRelease::Observed(now)
                    } else {
                        BackRelease::Pending
                    }
                } else {
                    // A missing identity witness or a chord is not a release.
                    BackRelease::Pending
                }
            }
        };
        let changed = next != self.release
            && !(matches!(next, BackRelease::Observed(_)) && self.release.is_current(now));
        self.release = next;
        changed
    }
}

#[derive(Clone, Default, PartialEq)]
struct View {
    live: Option<LiveInput>,
    // Preserve per-axis validity before making the rounded UI snapshot.
    // This is display-only, not authority for a device or a calibration write.
    analog: Option<[details::Side; 2]>,
    // A reader may follow only the same proven composite and interface, never a
    // USB/Bluetooth look-alike. Transport, live endpoint and receipts are per epoch.
    bound: Option<Arc<Device>>,
    transport: Option<client::ConnectionKind>,
    has_rumble: bool,
    pulse_requested: bool,
    probe_count: u32,
    probe_interval_ms: Option<u128>,
    last_probe: Option<Instant>,
    probe_ticket: Option<ProbeTicket>,
    probe_key_edge: bool,
    motion_capture: super::controller_wizard::MotionCapture,
    // Presentation only: no report, sample, or bias can survive disconnection.
    gyro_sampling_disconnected: bool,
    gyro_scope: Option<GyroCalibrationScope>,
    gyro_report: Option<client::pads::GyroReportStamp>,
    motion_back: bool,
    seen: Buttons,
    disconnected: bool,
    armed: Vec<Arc<ProbeAddress>>,
    generation: Option<u32>,
    fallback: Option<client::pads::FallbackQuickTestStamp>,
    rebound_focus: Option<Id>,
    host: Option<TestOrigin>,
    wizard_visit: Option<super::controller_wizard::WizardVisit>,
    wizard_input_observed_at: Option<Instant>,
    wizard_input_revision: u64,
    // The explicit intent is tied to one expired accepted-source observation,
    // never to a synthetic release or a future lapse of a resumed source.
    gyro_exit_explicit_at: Option<Instant>,
    gyro_exit_escape_down: bool,
    gyro_exit_retired_generation: Option<u32>,
    // The ordinary button test owns a separate observation lifetime. It may
    // not borrow the gyro wizard's capture clock or a retired device's presses.
    button_input_observed_at: Option<Instant>,
    button_input_revision: u64,
    button_visit: u64,
    button_exit_explicit: bool,
    button_exit_source: Option<ButtonExitSource>,
    selected_back_held: bool,
    held: Option<(String, Instant)>,
    exit: bool,
    opening: Option<Buttons>,
    stale: bool,
    motion_reason: MotionReason,
    selected_back_only: bool,
    exact_gyro_instance: bool,
    details: Option<details::Tracking>,
    detail_visit: Option<super::controller::DeviceDetailTestVisit>,
    retired: bool,
}

/// Same axis-presence/finite/range checks as the passive tester. No default
/// zero and no trigger requirement for a two-axis stick reading.
pub(super) fn calibration_stick_axes(live: &LiveInput) -> [Option<[f32; 4]>; 2] {
    details::Side::pair_from_live(live).map(|side| Some([
        side.raw[0]?, side.raw[1]?, side.calibrated[0]?, side.calibrated[1]?,
    ]))
}

fn owned_target(device: &Device) -> Option<EmulatedDevice> {
    use EmulatedDevice::*;
    if !device.id.ends_with("#ip=odin-0") || is_sysfs(device.backend) { return None; }
    match (device.vendor, device.product) {
        (0x28de, 0x1205) => Some(DeckUhid),
        (0x054c, 0x0ce6) => Some(DualSense),
        (0x045e, 0x028e) => Some(Xbox360),
        (0x045e, 0x0b12) => Some(XboxSeries),
        _ => None,
    }
}

fn profile_allows_probe(profile: EmulatedDevice) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::bigpicture::odin::controller_target::ArmadaControllerTarget;
        ArmadaControllerTarget::from_armada_id(profile.inputplumber_target_id())
            .is_some_and(|target| target.supports_rumble_probe())
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = profile; true } // Other platforms use the observed endpoint alone.
}

const PROBE_COOLDOWN: Duration = Duration::from_millis(600);
const PROBE_RECEIPT_TTL: Duration = Duration::from_secs(8);
const PROBE_REQUEST_TTL: Duration = Duration::from_secs(2);
const PROBE_Y: u32 = 0x8000;

// A denied enqueue is a failed attempt; a missing receipt from an
// admitted request is unverified, never another endpoint's result.
fn recent_probe_feedback(age: Option<Duration>, requested: bool,
    measured: impl FnOnce() -> Option<client::pads::haptics::PulseFeedback>,
) -> Option<client::pads::haptics::PulseFeedback> {
    use client::pads::haptics::PulseFeedback;
    age.filter(|age| *age < PROBE_RECEIPT_TTL)?;
    if !requested { return Some(PulseFeedback::NotDelivered); }
    measured()
}

fn probe_repaint_after(age: Option<Duration>, feedback: Option<client::pads::haptics::PulseFeedback>) -> Option<Duration> {
    let age = age.filter(|age| *age < PROBE_RECEIPT_TTL)?;
    let mut delay = PROBE_RECEIPT_TTL - age;
    if age < PROBE_COOLDOWN { delay = delay.min(PROBE_COOLDOWN - age); }
    if age < PROBE_REQUEST_TTL && feedback == Some(client::pads::haptics::PulseFeedback::Requested) {
        delay = delay.min(Duration::from_millis(150)).min(PROBE_REQUEST_TTL - age);
    }
    Some(delay)
}

fn probe_ready(read_only: bool, leaving: bool, endpoint: bool, enabled: bool,
               last: Option<Instant>, now: Instant) -> bool {
    !read_only && !leaving && endpoint && enabled
        && last.is_none_or(|at| now.saturating_duration_since(at) >= PROBE_COOLDOWN)
}

impl View {
    fn clear_input_display(&mut self) {
        self.live = None;
        self.analog = None;
    }

    // Called on the UI copy. Never grant a rounded value a new timestamp or
    // alter the callback's watermark just because the screen repainted.
    fn refresh_motion_display(&mut self, now: Instant) -> Option<Duration> {
        if self.details.is_some() { return None; }
        if let Some(stamp) = self.gyro_report.filter(|stamp| stamp.is_fresh_at(now)) {
            return Some(client::pads::GYRO_REPORT_MAX_AGE - now.duration_since(stamp.received_at));
        }
        self.gyro_report = None;
        self.gyro_scope = None;
        if let Some(live) = &mut self.live {
            live.has_motion = false;
        }
        None
    }

    fn record_probe_attempt(&mut self, now: Instant, dispatched: Option<ProbeTicket>) {
        let now = dispatched.as_ref().map_or(now, |ticket| ticket.requested_at(now));
        if let Some(previous) = self.probe_ticket.take() { previous.retire(); }
        if dispatched.is_some() {
            self.probe_count = self.probe_count.saturating_add(1);
            self.probe_interval_ms = self.last_probe.filter(|_| self.pulse_requested)
                .map(|previous| now.saturating_duration_since(previous).as_millis());
        }
        self.last_probe = Some(now);
        self.pulse_requested = dispatched.is_some();
        self.probe_ticket = dispatched;
    }

    fn retire_probe(&mut self) {
        if let Some(ticket) = self.probe_ticket.take() { ticket.retire(); }
        self.last_probe = None;
        self.pulse_requested = false;
        self.probe_count = 0;
        self.probe_interval_ms = None;
        self.probe_key_edge = false;
    }

    // A second pad can time a long return without owning the selected
    // controller's probe, capture, or touch controls before that threshold.
    fn back_blocks_selected(&self) -> bool {
        if self.button_test_root() || self.host == Some(TestOrigin::WizardGyro) {
            self.selected_back_held
        } else {
            self.held.is_some()
        }
    }

    fn can_consume_probe(&self, presented: &View) -> bool {
        !self.retired && !self.exit && !self.back_blocks_selected() && !self.motion_back
            && self.has_rumble && self.live.is_some() && same_gyro_controller(presented, self)
    }

    fn wizard_host_current(&self, current: Option<super::controller_wizard::WizardVisit>) -> bool {
        self.host.filter(|origin| origin.pins_instance()).is_none_or(|origin|
            self.wizard_visit.is_some_and(|visit| visit.admits(origin, current)))
    }

    fn wizard_input_remaining(&self, now: Instant) -> Option<Duration> {
        let age = now.checked_duration_since(self.wizard_input_observed_at?)?;
        let remaining = details::MAX_SAMPLE_AGE.checked_sub(age)?;
        (!self.disconnected && self.live.is_some() && !remaining.is_zero()).then_some(remaining)
    }

    fn gyro_exit_wait_source(&self) -> Option<&ButtonExitSource> {
        if self.host != Some(TestOrigin::WizardGyro) || !self.exit || self.retired
            || self.disconnected || self.wizard_visit.is_none() || self.bound.is_none()
            || self.live.is_none() {
            return None;
        }
        self.button_exit_source.as_ref().filter(|source| source.release != BackRelease::Disconnected)
    }

    fn gyro_exit_recovery_at(&self, now: Instant) -> Option<Instant> {
        let source = self.gyro_exit_wait_source()?;
        let fresh_selected_back = self.wizard_input_remaining(now).is_some()
            && self.live.as_ref().is_some_and(|live| live.raw_buttons & source.back != 0);
        (source.remaining(now)?.is_zero() && !source.release.is_current(now)
            && !fresh_selected_back).then_some(source.last_observed_at)
    }

    fn request_gyro_exit_recovery(&mut self, presented: &Self, at: Instant, now: Instant) -> bool {
        // Paint may have been overtaken by a publication. Revalidate the
        // exact visit, selected controller, source, and picture under lock.
        if self.gyro_exit_recovery_at(now) != Some(at)
            || self.wizard_visit != presented.wizard_visit
            || self.wizard_input_revision != presented.wizard_input_revision
            || !self.bound.as_ref().zip(presented.bound.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            || !self.button_exit_source.as_ref().zip(presented.button_exit_source.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(&a.address, &b.address)) {
            return false;
        }
        self.gyro_exit_explicit_at = Some(at);
        true
    }

    fn clear_wizard_input_feedback(&mut self) {
        // A quiet-looking gap is not an observed release. Retain the
        // selected visit and already accepted exit, but no test history or
        // physical hold may cross the gap.
        self.clear_input_display();
        self.seen = Buttons::default();
        self.opening = None;
        self.armed.clear();
        self.held = None;
    }

    fn button_test_root(&self) -> bool { self.host == Some(TestOrigin::ExistingRoot) }

    fn pins_selected_generation(&self) -> bool {
        self.button_test_root() || self.detail_visit.is_some()
            || self.host.is_some_and(TestOrigin::pins_instance)
    }

    fn selected_generation_current(&self, current: Option<u32>) -> bool {
        // Even None -> Some may describe a different physical visit on the
        // same recycled ID; only a fresh explicit selection admits that visit.
        !self.pins_selected_generation() && self.generation.is_none()
            || self.generation == current
    }

    fn button_input_remaining(&self, now: Instant) -> Option<Duration> {
        let age = now.checked_duration_since(self.button_input_observed_at?)?;
        let remaining = details::MAX_SAMPLE_AGE.checked_sub(age)?;
        (!self.disconnected && !self.retired && self.bound.is_some()
            && self.live.is_some() && !remaining.is_zero()).then_some(remaining)
    }

    fn forget_button_feedback(&mut self) {
        self.clear_input_display();
        self.seen = Buttons::default();
        self.opening = None;
        self.armed.clear();
        self.held = None;
        self.button_input_observed_at = None;
        self.button_input_revision = self.button_input_revision.wrapping_add(1);
        self.retire_probe();
    }

    fn resolve<'a>(&self, initial: &Device, pads: &'a [DetectedController],
        generation: impl Fn(&str) -> Option<u32>,
    ) -> Option<(&'a DetectedController, bool)> {
        if self.disconnected { return None; }
        // A detail test cannot upgrade the generation it admitted. Use one
        // observation for both this equality check and the detail source check.
        let detail_generation = self.detail_visit.as_ref().map(|_| generation(&initial.id));
        if detail_generation.is_some_and(|current| !self.selected_generation_current(current)) {
            return None;
        }
        let generation = |id: &str| detail_generation.unwrap_or_else(|| generation(id));
        if let Some(expected) = self.fallback {
            let mut exact = pads.iter().filter(|pad| initial.matches(pad) && self.transport == Some(pad.connection)
                && initial.has_gyro == pad.has_gyro && wizard_generation_current(self.host,self.generation,generation(&pad.id))
                && pad.live.fallback_quicktest.is_some_and(|stamp| stamp.at_or_after(expected)));
            let pad = exact.next()?;
            if exact.next().is_some() || !addressable(pads, pad) { return None; }
            if let Some(visit) = &self.detail_visit {
                if !visit.resolve(pads, &generation).is_some_and(|selected| std::ptr::eq(selected, pad)) { return None; }
            }
            return Some((pad, false));
        }
        if let Some(visit) = &self.detail_visit {
            // The detail card is a physical visit, not a generic observer that
            // can follow a replacement Odin composite or reusable input slot.
            return visit.resolve(pads, generation).map(|pad| (pad, false));
        }
        let bound = self.bound.as_deref().unwrap_or(initial);
        let transport_matches = |pad: &DetectedController| self.transport.is_none_or(|kind| kind == pad.connection);
        let mut same = pads.iter().filter(|p| !is_sysfs(p.backend) && p.id.trim() == bound.id.trim());
        if let Some(pad) = same.next() {
            return (same.next().is_none() && bound.matches(pad) && transport_matches(pad)
                && bound.has_gyro == pad.has_gyro && addressable(pads, pad)
                && self.selected_generation_current(generation(&pad.id)))
                .then_some((pad, false));
        }
        if self.exact_gyro_instance || self.host.is_some_and(TestOrigin::pins_instance) { return None; }
        // A changed instance ID has no stable meaning for external USB/Bluetooth twins.
        // Only the launcher's source-bound primary Odin stream has a trusted composite mark.
        let profile = owned_target(self.bound.as_ref()?)?;
        let mut primary = pads.iter().filter(|p| !is_sysfs(p.backend) && p.id.ends_with("#ip=odin-0"));
        let pad = primary.next()?;
        (primary.next().is_none() && addressable(pads, pad) && transport_matches(pad)
            && pad.backend == bound.backend && pad.name == bound.name && pad.has_gyro == bound.has_gyro
            && owned_target(&Device::from(pad)) == Some(profile)).then_some((pad, true))
    }

    fn retire_calibration(&mut self) {
        // The subscription is dropped only after releasing this lock. A late
        // callback may still hold an Arc, but cannot republish or stage samples.
        self.retired = true;
        self.retire_probe();
        self.details = None;
        self.bound = None;
        self.clear_input_display();
        self.wizard_input_observed_at = None;
        if self.button_test_root() { self.forget_button_feedback(); }
        self.transport = None;
        self.fallback = None;
        self.armed.clear();
        self.held = None;
        self.motion_capture.stop();
        self.gyro_scope = None;
        self.gyro_report = None;
        self.motion_back = false;
    }

    fn select_detail_section(&mut self, bound: &Arc<Device>, revision: u64,
                             picked: details::Section, observed_at: Instant) -> bool {
        if self.retired || self.disconnected || self.exit || self.held.is_some()
            || !self.bound.as_ref().is_some_and(|current| Arc::ptr_eq(current, bound)) {
            return false;
        }
        self.details.as_mut().is_some_and(|tracking| tracking.select_at(revision, picked, observed_at))
    }

    fn ingest(&mut self, chosen: &Device, all: &DetectionSnapshot, swap: bool, now: Instant) -> bool {
        self.ingest_pads(chosen, &all.controllers, swap, now)
    }

    fn ingest_pads(&mut self, chosen: &Device, pads: &[DetectedController], swap: bool, now: Instant) -> bool {
        self.ingest_pads_with_generation(chosen, pads, swap, now, reader_generation)
    }

    fn ingest_pads_with_generation(&mut self, chosen: &Device, pads: &[DetectedController],
        swap: bool, now: Instant, generation: impl Fn(&str) -> Option<u32>,
    ) -> bool {
        self.ingest_observation(chosen, pads, swap, now, generation, true)
    }

    fn retire_selected_observation(&mut self, chosen: &Device, swap: bool, now: Instant) -> bool {
        // A rejected selected-device frame is not an empty inventory: it
        // cannot establish that a different exit source was unplugged.
        self.ingest_observation(chosen, &[], swap, now, reader_generation, false)
    }

    fn ingest_observation(&mut self, chosen: &Device, pads: &[DetectedController],
        swap: bool, now: Instant, generation: impl Fn(&str) -> Option<u32>, inventory: bool,
    ) -> bool {
        if self.retired { return false; }
        let mut previous = self.clone();
        let button_test = self.button_test_root();
        if button_test && self.live.is_some() && self.button_input_remaining(now).is_none() {
            // No report for a whole observation window is not a release.
            // Require a new baseline; a held-on-resume key is not a new test.
            self.forget_button_feedback();
        } else if matches!(self.host, Some(TestOrigin::WizardObserve | TestOrigin::WizardGyro))
            && self.live.is_some() && self.wizard_input_remaining(now).is_none()
        {
            // The first published report after a lapse is a new baseline,
            // not evidence that Back stayed held between observations.
            self.clear_wizard_input_feedback();
        }
        let back = if swap { 0x1000 } else { 0x2000 };
        let chosen_id = self.bound.as_deref().unwrap_or(chosen).id.trim();
        let match_count = if chosen_id.is_empty() {
            0
        } else {
            pads.iter()
                .filter(|p| !is_sysfs(p.backend) && p.id.trim() == chosen_id)
                .count()
        };
        if let Some((pad, rebound)) = self.resolve(chosen, pads, &generation)
            .filter(|(pad, rebound)| !button_test || *rebound
                || self.selected_generation_current(generation(&pad.id))) {
            if rebound {
                self.retire_probe();
                // Preserve the existing proven primary-composite rebind,
                // never a same-named external twin; start clean button/Back
                // and touch epochs, with the new actual reader generation.
                *self = Self { selected_back_only: self.selected_back_only, host: self.host,
                    generation: button_test.then(|| generation(&pad.id)).flatten(),
                    button_visit: self.button_visit,
                    button_input_revision: if button_test { self.button_input_revision.wrapping_add(1) } else { 0 },
                    rebound_focus: Some(Id::unique(("bp-set-row", CONTROLLER, controller_test_row_key(pad)))),
                    details: self.details.is_some().then(details::Tracking::default), ..Self::default() };
            }
            if self.bound.is_none() {
                let next = Device::from(pad);
                if !next.has_gyro && owned_target(&next)
                    == Some(EmulatedDevice::Xbox360)
                    && matches!(&self.motion_reason, MotionReason::HardwareUnavailable)
                {
                    self.motion_reason = MotionReason::VirtualXbox360 { target_profile: "xb360".into() };
                }
                self.bound = Some(Arc::new(next));
                // Explicitly selected readers retain the admitted generation.
                // A second lookup can already describe a replacement.
                if !self.pins_selected_generation() {
                    self.generation = generation(&pad.id);
                }
            }
            self.transport = Some(pad.connection);
            if self.fallback.is_some() { self.fallback = pad.live.fallback_quicktest; }
            self.has_rumble = pad.has_rumble;
            if !pad.has_rumble {
                self.retire_probe();
            } else {
                let bits = Buttons::from_live(&pad.live).0;
                if self.selected_back_only || bits & !PROBE_Y != 0 {
                    // A chord that arrives before the next repaint cancels the edge.
                    self.probe_key_edge = false;
                } else if bits == PROBE_Y
                    && self.live.as_ref().is_some_and(|last| Buttons::from_live(last).0 == 0) {
                    // Only neutral -> Y on this endpoint; never a held-on-entry Y,
                    // another pad, or the tail of a Guide/Back/paddle chord.
                    self.probe_key_edge = true;
                }
            }
            let pressed = Buttons::observed(&pad.live);
            // A held confirm or stuck button on entry must not mark that
            // control as tested or prevent checking other buttons.
            let pending = self.opening.get_or_insert(pressed);
            pending.0 &= pressed.0;
            self.seen.0 |= pressed.0 & !pending.0;
            self.gyro_report = pad.live.raw_gyro_report.filter(|stamp|
                self.details.is_none() && pad.has_gyro && pad.live.has_motion && stamp.is_fresh_at(now)
                    && pad.live.raw_gyro.iter().all(|v| v.is_finite()));
            let scope = self.gyro_report.filter(|_| !self.selected_back_only)
                .and_then(|_| gyro_calibration_snapshot(&pad.id).map(|(scope, _)| scope));
            let scope_replaced = self.gyro_scope.as_ref().zip(scope.as_ref())
                .is_some_and(|(previous, current)| previous != current);
            self.gyro_scope = scope;
            // A B press wins even if it was released before the next UI frame.
            self.motion_back |= !self.exact_gyro_instance && pad.live.raw_buttons & back != 0;
            if self.motion_back {
                self.motion_capture.stop();
            } else if scope_replaced
                && (self.motion_capture.started() || self.motion_capture.failure_at(now).is_some()) {
                self.motion_capture.retire(MotionFailure::Lost);
            } else {
                // The runtime drops its bias scope when reports expire. That
                // absence is not evidence that the still bound pad changed.
                self.motion_capture.publish_scoped(
                    self.gyro_report, self.gyro_scope.is_some(), pad.live.raw_gyro, now,
                );
            }
            if let Some(details) = &mut self.details {
                let motion_capable = pad.has_gyro && self.bound.as_deref()
                    .and_then(owned_target).is_none_or(EmulatedDevice::is_motion_capable);
                let previous_buttons = (!self.exit && self.held.is_none())
                    .then(|| self.live.as_ref().map(|previous| previous.raw_buttons)).flatten();
                details.ingest(&pad.live, previous_buttons, now, motion_capable);
            }
            if self.host.is_some_and(TestOrigin::pins_instance) {
                let back_down = pad.live.raw_buttons & back != 0;
                if self.wizard_input_remaining(now).is_none()
                    || self.live.as_ref().is_some_and(|live| (live.raw_buttons & back != 0) != back_down)
                {
                    self.wizard_input_revision = self.wizard_input_revision.wrapping_add(1);
                }
                self.wizard_input_observed_at = Some(now);
            }
            if button_test { self.button_input_observed_at = Some(now); }
            self.analog = Some(details::Side::pair_from_live(&pad.live));
            self.live = Some(visible(&pad.live));
            self.stale = false;
        } else if !chosen_id.is_empty()
            && match_count == 0
            && self.fallback.is_none()
            && !self.exact_gyro_instance
            && !self.host.is_some_and(TestOrigin::pins_instance)
            && self.detail_visit.is_none()
            && !self.stale
            && self.live.is_none()
            && (!button_test || previous.bound.is_none())
            && !self.disconnected
        {
            // An inspection can start halfway through a host enumeration.
            // One empty publication at that boundary is inconclusive.
            self.stale = true;
        } else {
            // Reconnection requires a new explicit selection, even if a
            // recycled slot, device path or SDL instance ID looks familiar.
            let in_gyro_wizard = self.host == Some(TestOrigin::WizardGyro);
            self.gyro_sampling_disconnected |= in_gyro_wizard && self.motion_capture.started();
            let wizard_attempt_lost = in_gyro_wizard
                && (self.motion_capture.started() || self.motion_capture.failure_at(now).is_some());
            self.disconnected = true;
            self.bound = None;
            self.generation = None;
            if button_test && !previous.disconnected { self.forget_button_feedback(); }
            // Retain the historical stamp only for negative retirement of
            // its own old held state; disconnected views never resolve again.
            if self.fallback.is_some() {
                self.armed.clear();
                self.held = None;
                self.motion_back = false;
            }
            self.rebound_focus = None;
            self.transport = None;
            self.has_rumble = false;
            self.retire_probe();
            self.clear_input_display();
            if let Some(details) = &mut self.details { *details = details::Tracking::default(); }
            if wizard_attempt_lost { self.motion_capture.retire(MotionFailure::Lost); }
            else { self.motion_capture.stop(); }
            self.gyro_scope = None;
            self.gyro_report = None;
            self.seen = Buttons::default();
            self.opening = None;
            self.stale = false;
            self.wizard_input_observed_at = None;
            if self.host == Some(TestOrigin::WizardObserve) {
                self.armed.clear();
                self.held = None;
            }
            self.motion_reason = MotionReason::HardwareUnavailable;
        }
        self.selected_back_held = self.live.as_ref()
            .is_some_and(|live| live.raw_buttons & (back | 0x0400) == back);
        // Only a release on this connection authorizes its next Back hold.
        // Forget missing, ambiguous and chorded sources independently.
        let unique = |p: &DetectedController| addressable(pads, p);
        self.armed.retain(|device| {
            pads.iter().any(|p| {
                device.matches_generation(p, generation(&p.id)) && unique(p)
                    && p.live.raw_buttons & (back | 0x0400) != (back | 0x0400)
            })
        });
        if self.live.is_some() || self.disconnected {
            for p in pads.iter().filter(|p| !self.selected_back_only || self.bound.as_ref().is_some_and(|d| d.matches(p))) {
                let current_generation = generation(&p.id);
                if p.live.raw_buttons & back == 0 && unique(p)
                    && !self.armed.iter().any(|d| d.matches_generation(p, current_generation))
                {
                    self.armed.push(Arc::new(ProbeAddress {
                        pad: Device::from(p), transport: p.connection, generation: current_generation,
                    }));
                }
            }
        }
        let old = self.held.as_ref().map(|h| h.0.as_str());
        let down = pads
            .iter()
            // Guide + A/B is a chord, not a long press of back.
            .filter(|pad| pad.live.raw_buttons & (back | 0x0400) == back)
            .filter_map(|p| self.armed.iter()
                .find(|d| d.matches_generation(p, generation(&p.id)))
                .map(|address| (p, address.clone())))
            .min_by_key(|(pad, _)| Some(pad.id.as_str()) != old);
        match down {
            Some((pad, address)) => {
                if old != Some(pad.id.as_str()) {
                    self.held = Some((pad.id.clone(), now));
                }
                if self
                    .held
                    .as_ref()
                    .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= HOLD)
                {
                    // Remember the proven physical source even if the gyro
                    // paint and resume baseline discard its stale hold.
                    if (button_test || self.host == Some(TestOrigin::WizardGyro)) && !self.exit {
                        self.button_exit_source = Some(ButtonExitSource {
                            address, back, release: BackRelease::Pending, last_observed_at: now,
                        });
                    }
                    self.exit = true;
                }
            }
            _ => self.held = None,
        }
        let gyro_wizard = self.host == Some(TestOrigin::WizardGyro);
        let release_changed = inventory && self.button_exit_source.as_mut()
            .is_some_and(|source| {
                let expired = source.remaining(now).is_some_and(|remaining| remaining.is_zero());
                let at = source.last_observed_at;
                let changed = source.observe(pads, now, &generation);
                changed || (expired && source.last_observed_at != at
                    && gyro_wizard)
            });
        // Only the selected Back or the accepted exit can fence selected
        // controls. A press/release on that source between paints must
        // still restart the quiet interval.
        let selected_back_changed = self.selected_back_held != previous.selected_back_held;
        if button_test && (selected_back_changed || self.exit != previous.exit || release_changed) {
            self.button_input_revision = self.button_input_revision.wrapping_add(1);
        }
        if self.host == Some(TestOrigin::WizardGyro) && (selected_back_changed
            || self.exit != previous.exit || (self.exit && self.held != previous.held) || release_changed) {
            self.wizard_input_revision = self.wizard_input_revision.wrapping_add(1);
        }
        if self.back_blocks_selected() || self.exit || self.motion_back {
            self.retire_probe();
        }
        if (self.held != previous.held || self.exit != previous.exit)
            && let Some(details) = &mut self.details {
            details.invalidate_selection();
        }
        let renewed = previous.details.as_mut().zip(self.details.as_ref())
            .is_some_and(|(old, new)| old.compare_at(new, now));
        // Idle identical sensor values should not repaint merely because the report id changed.
        // The capture watermark and scope still wake an active calibration or revocation.
        if previous.gyro_report.is_some_and(|old| old.is_fresh_at(now)
            && self.gyro_report.is_some_and(|new| new.same_stream(old))) {
            previous.gyro_report = self.gyro_report;
        }
        let wizard_input_resumed = self.wizard_input_remaining(now).is_some()
            && previous.wizard_input_remaining(now).is_none();
        // Refresh the expiry deadline without repainting unchanged axes on
        // every input publication.
        previous.wizard_input_observed_at = self.wizard_input_observed_at;
        if !release_changed {
            previous.button_exit_source.clone_from(&self.button_exit_source);
        }
        let button_input_resumed = button_test && self.button_input_remaining(now).is_some()
            && previous.button_input_remaining(now).is_none();
        previous.button_input_observed_at = self.button_input_observed_at;
        if previous.fallback.zip(self.fallback).is_some_and(|(old,new)| old.same_source(new)) {
            previous.fallback = self.fallback; // raw subpixel changes alone do not wake the UI
        }
        renewed || wizard_input_resumed || button_input_resumed || *self != previous
    }
}

pub(super) struct Test {
    pad: Device,
    shared: Arc<Mutex<View>>,
    _subscription: Option<Box<dyn Send + Sync>>,
    leaving: bool,
    quiet_since: Option<Instant>,
    quiet_detail_epoch: Option<Arc<Device>>,
    quiet_detail_revision: Option<u64>,
    calibration: PadCalibration,
    gyro_calibrator: GyroCalibrator,
    gyro_scope: Option<GyroCalibrationScope>,
    read_only: bool,
}

impl Test {
    fn begin(
        request: TestRequest,
        ctx: &Context,
        swap: bool,
        rt: &tokio::runtime::Handle,
    ) -> Self {
        let TestRequest { mut pad, transport, generation, fallback, display_name: label, origin,
            detail_visit, wizard_visit, .. } = request;
        let read_only = origin.read_only();
        static BUTTON_VISIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let button_visit = if origin == TestOrigin::ExistingRoot {
            BUTTON_VISIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        } else { 0 };
        let shared = Arc::new(Mutex::new(View { transport: Some(transport), selected_back_only: read_only,
            button_visit,
            host: Some(origin), generation, fallback,
            details: (origin == TestOrigin::CalibrationReadOnly).then(details::Tracking::default),
            detail_visit, wizard_visit, ..View::default() }));
        let data = shared.clone();
        let watch = pad.clone();
        // Match against the exact observed name. Only the display copy is sanitized.
        pad.name = if origin == TestOrigin::ExistingRoot {
            super::pad_details::visible_device_name(&watch.name, &watch.id).unwrap_or(label)
        } else { label };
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
                    if !view.retired && !view.disconnected && view.bound.as_ref().is_none_or(|b| b.id == probe_pad.id)
                        && !(owned_target(&probe_pad).is_some() && matches!(&reason, MotionReason::HardwareUnavailable))
                        && view.motion_reason != reason {
                        view.motion_reason = reason;
                        drop(view);
                        probe_wake.request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = rt;
        let observe = move |next: &DetectionSnapshot| {
            // Never hold the tester lock while reading the producer snapshot.
            let observed = fallback.and_then(|expected| next.controllers.iter().find(|p| watch.matches(p))
                .and_then(client::pads::fallback_quicktest_source)
                .filter(|stamp| stamp.at_or_after(expected)));
            let changed = {
                let mut view = data.lock().unwrap_or_else(|e| e.into_inner());
                if fallback.is_some() && observed.is_none() {
                    view.retire_selected_observation(&watch, swap, Instant::now())
                } else {
                    view.ingest(&watch, next, swap, Instant::now())
                }
            };
            if changed {
                wake.request_repaint_after_for(Duration::from_millis(16), egui::ViewportId::ROOT);
            }
        };
        // The wizard's read-only view must not take ownership of launcher
        // input (or evict an existing inspection). Both handles stop on exit.
        let guard: Box<dyn Send + Sync> = if read_only {
            Box::new(DetectionSnapshot::observe_inputs(observe))
        } else {
            Box::new(DetectionSnapshot::inspect_inputs(observe))
        };
        let has_gyro = pad.has_gyro;
        Self {
            pad,
            shared,
            _subscription: Some(guard),
            leaving: false,
            quiet_since: None,
            quiet_detail_epoch: None,
            quiet_detail_revision: None,
            calibration: client::controller_settings().calibration.clamped(),
            gyro_calibrator: GyroCalibrator::new(has_gyro && !read_only),
            gyro_scope: None,
            read_only,
        }
    }

    fn calibration_exit_barrier(&mut self, clock: impl FnOnce() -> Instant,
                                input_clear: bool, swap: bool) -> (bool, bool, Instant) {
        // The frame's earlier draw snapshot is not a release witness. Recheck
        // the live selected observer and commit retirement under its lock.
        let shared = self.shared.clone();
        let mut latest = shared.lock().unwrap_or_else(|e| e.into_inner());
        let now = clock();
        let same_epoch = match (&self.quiet_detail_epoch, &latest.bound) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let revision = latest.details.as_ref().map(details::Tracking::revision)
            .or_else(|| latest.host.filter(|origin| origin.pins_instance()).map(|_| latest.wizard_input_revision));
        // A same-device Back press/release or an observation lapse can
        // happen entirely between UI frames. Its continuity revision must
        // fence the quiet interval too; the current neutral word alone
        // cannot prove the intervening interval stayed quiet.
        if !same_epoch || self.quiet_detail_revision != revision {
            self.quiet_since = None;
            self.quiet_detail_epoch = latest.bound.clone();
            self.quiet_detail_revision = revision;
        }
        let lost = latest.disconnected || latest.bound.is_none() || latest.live.is_none();
        let back = if swap { 0x1000 } else { 0x2000 };
        let gyro_wizard = latest.host == Some(TestOrigin::WizardGyro);
        let fresh_wizard_input = latest.wizard_input_remaining(now).is_some();
        // Only explicit Back may ignore an expired ordinary-input picture.
        // This is a quiet-window decision, not a synthesized pad release.
        let explicit_gyro_return = gyro_wizard && !latest.exit;
        let explicit_recovery = latest.gyro_exit_explicit_at.is_some()
            && latest.gyro_exit_explicit_at == latest.gyro_exit_recovery_at(now);
        if !explicit_recovery { latest.gyro_exit_explicit_at = None; }
        let selected_back = latest.live.as_ref().is_some_and(|live| live.raw_buttons & back != 0);
        let back_held = !(explicit_recovery || explicit_gyro_return && !fresh_wizard_input)
            && (selected_back || (!lost && gyro_wizard && latest.held.is_some()));
        // A pad-triggered exit keeps its exact source even when the selected
        // controller is silent or another controller reports neutral.
        let release_observed = lost || !latest.exit || explicit_recovery || if gyro_wizard {
            latest.button_exit_source.as_ref().is_some_and(|source| source.release.is_current(now))
        } else {
            latest.details.as_ref().is_some_and(|tracking| tracking.sample(now).is_some())
                || (latest.host.is_some_and(TestOrigin::pins_instance) && fresh_wizard_input)
        };
        let ready = self.quiet(now, input_clear && !back_held && release_observed);
        if ready {
            if explicit_recovery {
                latest.gyro_exit_retired_generation = latest.button_exit_source.as_ref()
                    .and_then(|source| source.address.generation).filter(|generation| *generation != 0);
            }
            latest.retire_calibration();
        }
        (ready, lost, now)
    }

    // Ordinary button test return: a controller hold cannot inherit an old
    // quiet interval across a gap or another controller. Explicit touch/key
    // Back remains usable; the existing host inspection suppresses held keys
    // individually when navigation ownership returns.
    fn button_exit_barrier(&mut self, clock: impl Fn() -> Instant, input_clear: bool) -> (bool, bool, Instant) {
        let shared = self.shared.clone();
        let mut latest = shared.lock().unwrap_or_else(|e| e.into_inner());
        let now = clock();
        let same_epoch = match (&self.quiet_detail_epoch, &latest.bound) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let revision = Some(latest.button_input_revision);
        if !same_epoch || self.quiet_detail_revision != revision {
            self.quiet_since = None;
            self.quiet_detail_epoch = latest.bound.clone();
            self.quiet_detail_revision = revision;
        }
        let fresh = latest.button_input_remaining(now).is_some();
        let lost = latest.disconnected || latest.bound.is_none() || !fresh;
        let released = latest.button_exit_explicit || !latest.exit
            || latest.button_exit_source.as_ref().is_some_and(|source| source.release.is_current(now));
        let ready = self.quiet(now, input_clear && released);
        if ready { latest.retire_calibration(); }
        (ready, lost, now)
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

impl Drop for Test {
    fn drop(&mut self) {
        // Covers visibility/owner changes and other direct Settings teardown,
        // not only the normal Back path. Never hold the lock across dropping
        // the subscription guard itself.
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).retire_calibration();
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

pub(super) fn annotate_test_rows(ctx: &Context, rows: &mut [Row]) {
    for row in rows {
        if let Row::Button { label, act: Act::TestController(request), .. } = row {
            let address = ProbeAddress { pad: request.pad.clone(), transport: request.transport, generation: request.generation };
            *label = address.annotate(ctx, std::mem::take(label));
        }
    }
}

pub(super) use super::controller_wizard::TestOrigin;
#[cfg(test)]
use super::controller_calibration_active;

pub(super) struct TestRequest {
    pad: Device,
    transport: client::ConnectionKind,
    generation: Option<u32>,
    fallback: Option<client::pads::FallbackQuickTestStamp>,
    display_name: String,
    selector_name: Option<String>, // presentation only; the reader keeps display_name
    row_id: Id,
    origin: TestOrigin,
    detail_visit: Option<super::controller::DeviceDetailTestVisit>,
    wizard_visit: Option<super::controller_wizard::WizardVisit>,
}

impl TestRequest {
    pub(super) fn for_detail(item: &DetectedController, visit: super::controller::DeviceDetailTestVisit) -> Self {
        Self::for_pad(item, TestOrigin::CalibrationReadOnly, Some(visit))
    }

    fn for_pad(
        item: &DetectedController, origin: TestOrigin,
        detail_visit: Option<super::controller::DeviceDetailTestVisit>,
    ) -> Self {
        let key = controller_test_row_key(item);
        Self {
            pad: Device::from(item),
            transport: item.connection,
            generation: reader_generation(&item.id),
            fallback: fallback_test_source(origin, item),
            display_name: controller_label(item),
            selector_name: None,
            row_id: Id::unique(("bp-set-row", CONTROLLER, key.as_str())),
            origin,
            detail_visit,
            wizard_visit: None,
        }
    }

    fn current_wizard_visit(bp: &BigPicture, ctx: &Context) -> Option<super::controller_wizard::WizardVisit> {
        super::controller_wizard::WizardVisit::capture(
            current_controller_panel(bp), bp.page_focus_epoch,
            super::system::current_wake_epoch(), ctx.viewport_id(),
        )
    }

    pub(super) fn bind_wizard_visit(&mut self, bp: &BigPicture, ctx: &Context) -> bool {
        if self.origin.pins_instance() {
            self.wizard_visit = Self::current_wizard_visit(bp, ctx);
        }
        self.wizard_admitted(bp, ctx)
    }

    fn wizard_admitted(&self, bp: &BigPicture, ctx: &Context) -> bool {
        !self.origin.pins_instance()
            || (self.wizard_visit.is_some_and(|visit| visit.admits(self.origin, Self::current_wizard_visit(bp, ctx)))
                && (!super::controller::native_source_required() || self.generation.is_some()))
    }

    pub(super) fn display_name(&self) -> &str {
        self.selector_name.as_deref().unwrap_or(&self.display_name)
    }
}

fn fallback_test_required(origin: TestOrigin, backend: &str) -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && origin == TestOrigin::CalibrationReadOnly && matches!(backend, "evdev" | "js")
}

fn fallback_test_source(origin: TestOrigin, pad: &DetectedController) -> Option<client::pads::FallbackQuickTestStamp> {
    if !fallback_test_required(origin, pad.backend) { return None; }
    client::pads::fallback_quicktest_source(pad)
}

#[cfg(test)]
#[test]
fn w52_fallback_quicktest_does_not_admit_unsupported_backend_or_formal_calibration() {
    assert!(!fallback_test_required(TestOrigin::ExistingRoot, "evdev"));
    assert!(!fallback_test_required(TestOrigin::WizardObserve, "evdev"));
    assert!(!fallback_test_required(TestOrigin::WizardGyro, "js"));
    assert!(!fallback_test_required(TestOrigin::CalibrationReadOnly, "SDL3"));
    assert!(!fallback_test_required(TestOrigin::CalibrationReadOnly, "sysfs"));
    assert_eq!(fallback_test_required(TestOrigin::CalibrationReadOnly, "evdev"),
        cfg!(all(target_os = "linux", target_arch = "aarch64")));
}

fn activate_with(
    bp: &mut BigPicture,
    ctx: &Context,
    request: TestRequest,
    current: impl FnOnce() -> DetectionSnapshot,
    begin: impl FnOnce(TestRequest) -> Test,
) -> bool {
    activate_with_generation(bp, ctx, request, current, begin, reader_generation, configured_global_target)
}

fn activate_with_generation(
    bp: &mut BigPicture,
    ctx: &Context,
    request: TestRequest,
    current: impl FnOnce() -> DetectionSnapshot,
    begin: impl FnOnce(TestRequest) -> Test,
    generation: impl FnOnce(&str) -> Option<u32>,
    global: impl FnOnce() -> Option<EmulatedDevice>,
) -> bool {
    let from_calibration = request.origin != TestOrigin::ExistingRoot;
    if bp.settings.input_test.is_some() || !super::controller::controller_calibration_scope(bp)
        || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        || !request.wizard_admitted(bp, ctx)
        || !match request.detail_visit.as_ref() {
            Some(visit) => request.origin == TestOrigin::CalibrationReadOnly && visit.matches_host(bp, ctx),
            None => request.origin.allows_panel(current_controller_panel(bp)),
        }
    {
        return false;
    }
    // The cached visible row can outlive the actual connection. Use the same
    // exact latest-snapshot identity guard before opening the existing reader.
    let snapshot = current();
    let exact = request.detail_visit.as_ref().is_none_or(|visit| {
        visit.resolve(&snapshot.controllers, client::ActionSetSummary::input_action_device_generation)
            .is_some_and(|pad| request.pad.matches(pad) && pad.connection == request.transport)
    });
    let fallback_current = !fallback_test_required(request.origin, request.pad.backend)
        || request.fallback.is_some_and(|expected| snapshot.controllers.iter().any(|p|
            request.pad.matches(p) && p.connection == request.transport
                && fallback_test_source(request.origin, p).is_some_and(|stamp| stamp.at_or_after(expected))));
    let selected = snapshot.controllers.iter().find(|p| request.pad.matches(p)
        && p.connection == request.transport && request.pad.has_gyro == p.has_gyro
        && addressable(&snapshot.controllers, p));
    if !exact || !fallback_current || request.generation != generation(&request.pad.id)
        || !selected.is_some_and(|pad| request.origin != TestOrigin::WizardGyro
            || wizard_motion_gate(pad, &wizard_gyro_endpoints(&snapshot), global()).is_ok())
    {
        bp.settings.controller_cache = None;
        if let Some(visit) = &request.detail_visit {
            visit.restore_focus(bp, ctx, true);
        } else {
            focus_refresh(bp);
        }
        return true;
    }
    let row_id = request.row_id;
    if request.origin == TestOrigin::WizardGyro {
        let key = wizard_gyro_cancel_key(ctx);
        ctx.data_mut(|data| data.remove::<super::controller_wizard::WizardVisit>(key));
    }
    // The independent tester is never a device-settings editor; it owns its
    // own reader until Back. Drop the suspended parent's input subscription.
    bp.settings.retire_selected_stick_readback();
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
    if activate_with(bp, ctx, request, client::poll_controllers, |request| {
        Test::begin(request, ctx, swap, rt)
    }) {
        ctx.request_repaint();
    }
}

pub(super) fn device_rows(
    bp: &BigPicture, devices: &DetectionSnapshot, origin: TestOrigin,
) -> Vec<Row> {
    device_rows_with_labels(bp, devices, origin, None)
}

pub(super) fn settings_device_rows(
    bp: &BigPicture, ctx: &Context, devices: &DetectionSnapshot, origin: TestOrigin,
) -> Vec<Row> {
    // Rank against the same complete inventory as the parent, before any
    // permission or capability filter can remove a same-name device.
    let labels = super::controller::personalized_inventory_labels(ctx, &devices.controllers);
    device_rows_with_labels(bp, devices, origin, Some(&labels))
}

fn device_rows_with_labels(
    bp: &BigPicture, devices: &DetectionSnapshot, origin: TestOrigin,
    labels: Option<&[(&DetectedController, String)]>,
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
            let display_name = labels
                .and_then(|labels| labels.iter().find(|(pad, _)| std::ptr::eq(*pad, item)))
                .map_or_else(|| controller_label(item), |(_, label)| label.clone());
            if !addressable(&devices.controllers, item) {
                return Row::Info {
                    label: display_name,
                    value: (if is_sysfs(item.backend) { t!("No permissions") } else { t!("Input unavailable") }).into(),
                };
            }
            let key = controller_test_row_key(item);
            let mut request = TestRequest::for_pad(item, origin, None);
            let label = if labels.is_some() {
                let label = format!("{} · {display_name}", t!("Test input"));
                request.selector_name = Some(display_name);
                label
            } else {
                t!("Test input · {number} · {controller}", number = index + 1, controller = &display_name)
            };
            Row::Button {
                key,
                icon: icons::CONTROLLER,
                label,
                checked: false,
                danger: false,
                act: Act::TestController(request),
            }
        })
        .collect()
}

fn wizard_motion_gate(
    pad: &DetectedController, eligible: &[&DetectedController], global: Option<EmulatedDevice>,
) -> Result<(), String> {
    let targets = active_target_metadata(eligible, global);
    gyro_gate_warning(gyro_calibration_gate(pad, targets.as_deref())).map_or(Ok(()), Err)
}

fn wizard_gyro_endpoints(devices: &DetectionSnapshot) -> Vec<&DetectedController> {
    devices.controllers.iter().filter(|p| addressable(&devices.controllers, p)).collect()
}

fn wizard_gyro_device(devices: &DetectionSnapshot, global: Option<EmulatedDevice>) -> Result<&DetectedController, String> {
    let usable = wizard_gyro_endpoints(devices);
    // Preserve the existing explanation priority when no choices qualify.
    let primary = select_gyro_pad(&usable, global)
        .ok_or_else(|| t!("No accessible motion controller").to_owned())?;
    wizard_motion_gate(primary, &usable, global)?;
    Ok(primary)
}

/// Each addressable, motion-capable endpoint gets its own existing test
/// action, with the same display-only caption as the full parent inventory.
pub(super) fn wizard_gyro_rows(bp: &BigPicture, ctx: &Context, devices: &DetectionSnapshot) -> Vec<Row> {
    wizard_gyro_rows_with_target(bp, ctx, devices, configured_global_target())
}

fn wizard_gyro_rows_with_target(
    bp: &BigPicture, ctx: &Context, devices: &DetectionSnapshot, global: Option<EmulatedDevice>,
) -> Vec<Row> {
    let usable = wizard_gyro_endpoints(devices);
    let rows: Vec<_> = settings_device_rows(bp, ctx, devices, TestOrigin::WizardGyro).into_iter().filter(|row| {
        matches!(row, Row::Button { act: Act::TestController(req), .. }
            if usable.iter().any(|pad| req.pad.matches(pad) && wizard_motion_gate(pad, &usable, global).is_ok()))
    }).collect();
    if !rows.is_empty() { return rows; }
    let reason = wizard_gyro_device(devices, global).err()
        .unwrap_or_else(|| t!("Input unavailable").into());
    vec![Row::Info { label: t!("Gyro calibration").into(), value: reason }]
}

fn wizard_gyro_cancel_key(ctx: &Context) -> Id {
    Id::unique(("gyro-sampling-disconnect", ctx.viewport_id()))
}

pub(super) fn wizard_gyro_cancel_row(bp: &BigPicture, ctx: &Context) -> Option<Row> {
    let key = wizard_gyro_cancel_key(ctx);
    let current = TestRequest::current_wizard_visit(bp, ctx)?;
    let saved = ctx.data(|data| data.get_temp::<super::controller_wizard::WizardVisit>(key));
    saved.filter(|visit| visit.admits(TestOrigin::WizardGyro, Some(current)))
        .map(|_| Row::Info { label: t!("Gyro calibration").into(), value: display::gyro_cancelled_label().into() })
}

/// A visible choice is bound to the wizard's full live endpoint, never its
/// name, current slot, or array position. The Settings wizard and layout page
/// use the same motion gate; the latter offers explicit selection of twins.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) struct LayoutGyroChoice {
    device: Device,
    generation: Option<u32>,
    transport: client::ConnectionKind,
    pub(in crate::bigpicture) label: String,
    pub(in crate::bigpicture) unavailable: Option<String>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub(in crate::bigpicture) struct LayoutGyroBiasReadback {
    scope: GyroCalibrationScope,
    bias: GyroBias,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LayoutGyroBiasReadback {
    pub(in crate::bigpicture) fn label(&self) -> String {
        if self.bias.calibrated {
            let [x, y, z] = self.bias.offset_deg_s;
            format!("{} · {x:+.2}, {y:+.2}, {z:+.2} °/s", t!("Applied to the current connection"))
        } else {
            t!("No gyro bias is applied to this connection.").into()
        }
    }

    pub(in crate::bigpicture) fn can_clear(&self) -> bool { self.bias.calibrated }

    pub(in crate::bigpicture) fn clear_focus_id(&self, stem: Id) -> Id {
        // A retained touch/confirm from a preceding bias or source can
        // never be projected onto another Clear row after a repaint.
        stem.with((&self.scope, self.bias.calibrated, self.bias.offset_deg_s.map(f32::to_bits)))
    }

    fn matches(&self, other: &Self) -> bool {
        self.scope == other.scope && same_gyro_bias(self.bias, other.bias)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LayoutGyroChoice {
    pub(in crate::bigpicture) fn focus_id(&self, stem: Id) -> Id {
        stem.with((self.device.id.as_str(), self.device.backend, self.device.vendor, self.device.product,
            self.device.name.as_str(), self.device.has_gyro, self.generation, format!("{:?}", self.transport)))
    }

    fn selected<'a>(&self, devices: &'a DetectionSnapshot) -> Option<&'a DetectedController> {
        devices.controllers.iter().find(|p| self.device.matches(p) && self.device.has_gyro == p.has_gyro
            && self.transport == p.connection && self.generation == reader_generation(&p.id)
            && addressable(&devices.controllers, p))
    }

    pub(in crate::bigpicture) fn bias_readback(&self, devices: &DetectionSnapshot) -> Option<LayoutGyroBiasReadback> {
        let pad = self.selected(devices)?;
        let eligible: Vec<_> = devices.controllers.iter().filter(|p| addressable(&devices.controllers, p)).collect();
        wizard_motion_gate(pad, &eligible, configured_global_target()).ok()?;
        // The existing live bank scope is the observed IMU/source generation.
        // Reading or clearing a completed bias is not a new sample capture:
        // stationary users must not lose this control between raw reports.
        let (scope, bias) = gyro_calibration_snapshot(&pad.id)?;
        if self.generation != reader_generation(&pad.id) || !bias.offset_deg_s.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(LayoutGyroBiasReadback { scope, bias })
    }

    pub(in crate::bigpicture) fn clear_bias(
        &self, expected: &LayoutGyroBiasReadback, authorize: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> Result<(), String> {
        let unavailable = || t!("Gyro calibration is unavailable.").to_owned();
        if !expected.can_clear() { return Err(unavailable()); }
        // Reobserve the exact choice outside the wake lock, just as Start
        // does. The short authorized write/readback below performs no
        // subscription, restart, or fallback to an unrelated controller.
        let snapshot = client::poll_controllers();
        let readback = self.bias_readback(&snapshot).ok_or_else(unavailable)?;
        if !expected.matches(&readback) { return Err(unavailable()); }
        let mut attempted = false;
        let mut verified = false;
        let mut write = || {
            if attempted { return false; }
            attempted = true;
            verified = self.generation == reader_generation(&self.device.id)
                && verified_gyro_clear(expected.bias, || scoped_gyro_bias(&self.device.id, &expected.scope),
                    || expected.scope.clear_if_matches(expected.bias));
            verified
        };
        let accepted = authorize(&mut write);
        if accepted && verified { Ok(()) } else { Err(unavailable()) }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn layout_gyro_choices(devices: &DetectionSnapshot) -> Vec<LayoutGyroChoice> {
    let eligible: Vec<_> = devices.controllers.iter().filter(|p| addressable(&devices.controllers, p)).collect();
    let global = configured_global_target();
    eligible.iter().enumerate().map(|(index, &pad)| LayoutGyroChoice {
        device: Device::from(pad), transport: pad.connection, generation: reader_generation(&pad.id),
        label: t!("Controller {number} · {name}", number = index + 1, name = controller_label(pad)),
        unavailable: wizard_motion_gate(pad, &eligible, global).err(),
    }).collect()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const LAYOUT_GYRO_SAMPLE_AGE: Duration = Duration::from_millis(750);
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const LAYOUT_GYRO_TIMEOUT: Duration = super::controller_wizard::MOTION_CAPTURE_TIMEOUT;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutGyroState { Sampling, Applied, Lost, TimedOut, Rejected }

/// Page-owned passive tap. It never replaces Settings' input-test owner or
/// blocks normal Back navigation; only the explicit calibrated bias can write.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) struct LayoutGyroCalibration {
    scope: GyroCalibrationScope,
    device: Device,
    source: Arc<Mutex<(View, Option<Instant>)>>,
    subscription: Option<Box<dyn Send + Sync>>,
    cal: GyroCalibrator,
    started: Instant,
    virtual_target: Option<EmulatedDevice>,
    status: LayoutGyroState,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LayoutGyroCalibration {
    pub(in crate::bigpicture) fn start(choice: &LayoutGyroChoice, ctx: &Context) -> Result<Self, String> {
        let snapshot = client::poll_controllers();
        let pad = choice.selected(&snapshot)
            .ok_or_else(|| t!("The selected controller is no longer available.").to_owned())?;
        let eligible: Vec<_> = snapshot.controllers.iter().filter(|p| addressable(&snapshot.controllers, p)).collect();
        let virtual_target = configured_global_target();
        wizard_motion_gate(pad, &eligible, virtual_target)?;
        let (scope, bias) = gyro_calibration_snapshot(&pad.id)
            .ok_or_else(|| t!("Waiting for live motion input. Try again when a sample is available.").to_owned())?;
        let started = Instant::now();
        let report = pad.live.raw_gyro_report.filter(|stamp| pad.live.has_motion && stamp.is_fresh_at(started));
        if report.is_none() {
            return Err(t!("Waiting for live motion input. Try again when a sample is available.").into());
        }
        let mut cal = GyroCalibrator::with_prior_bias(true, bias);
        cal.start().map_err(|_| t!("Gyro calibration is unavailable.").to_owned())?;
        let mut view = View {
            transport: Some(pad.connection), exact_gyro_instance: true, generation: choice.generation,
            bound: Some(Arc::new(Device::from(pad))), gyro_scope: Some(scope.clone()),
            gyro_report: report, ..View::default()
        };
        if !view.motion_capture.start(report, started) {
            return Err(t!("Waiting for live motion input. Try again when a sample is available.").into());
        }
        let source = Arc::new(Mutex::new((view, None)));
        let received = source.clone();
        let device = Device::from(pad);
        let target = device.clone();
        let wake = ctx.clone();
        let swap = false; // Launcher Back is owned by the page; do not interpret raw B here.
        let subscription = Box::new(DetectionSnapshot::observe_inputs(move |next| {
            let mut lock = received.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            lock.0.ingest(&target, next, swap, now);
            lock.1 = Some(now);
            wake.request_repaint_after(Duration::from_millis(16));
        }));
        Ok(Self { scope, device, source, subscription: Some(subscription), cal,
            started, virtual_target, status: LayoutGyroState::Sampling })
    }

    /// Consume at most one new finite observation and verify the write against
    /// the same backend sensor generation. No persistent profile is implied.
    pub(in crate::bigpicture) fn tick(&mut self, ctx: &Context, authorize: impl FnOnce(&mut dyn FnMut() -> bool) -> bool) {
        if self.status != LayoutGyroState::Sampling {
            if self.status == LayoutGyroState::Applied
                && (self.source.lock().unwrap_or_else(|e| e.into_inner()).0.generation != reader_generation(&self.device.id)
                    || configured_global_target() != self.virtual_target
                    || scoped_gyro_bias(&self.device.id, &self.scope) != Some(self.cal.bias()))
            {
                self.status = LayoutGyroState::Lost;
            }
            return;
        }
        let virtual_target = configured_global_target();
        let mut lock = self.source.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let (view, observed) = &mut *lock;
        let failure = view.motion_capture.failure_at(now);
        let same_source = view.gyro_scope.as_ref().is_none_or(|scope| scope == &self.scope)
            && virtual_target == self.virtual_target
            && view.generation == reader_generation(&self.device.id)
            && failure != Some(MotionFailure::Lost);
        let prior=self.cal.bias();
        self.status = if let Some(reason) = layout_gyro_invalid_at(
            now, self.started, *observed, same_source, view.disconnected,
        ) {
            reason
        } else if let Some(failure) = failure {
            layout_motion_failure(Some(failure))
        } else if view.gyro_scope.as_ref() != Some(&self.scope) || !view.motion_capture.is_live_at(now) {
            LayoutGyroState::Lost
        } else if let Some(bias) = finish_gyro_sample(&mut self.cal, view.motion_capture.take(now), false) {
            let mut attempted=false;
            let mut verified=false;
            let mut write = || {
                if attempted { return false; }
                attempted=true;
                verified=view.motion_capture.is_live_at(Instant::now())
                    && view.generation == reader_generation(&self.device.id)
                    && verified_gyro_candidate(prior,bias,
                        ||scoped_gyro_bias(&self.device.id,&self.scope),
                        ||apply_gyro_calibration(&self.scope,bias));
                verified
            };
            let accepted=authorize(&mut write);
            if accepted && verified {
                LayoutGyroState::Applied
            } else {
                LayoutGyroState::Rejected
            }
        } else {
            LayoutGyroState::Sampling
        };
        if self.status != LayoutGyroState::Sampling {
            self.cal.cancel();
            view.retire_calibration();
            drop(lock); // Never drop a subscription while holding its callback lock.
            self.subscription = None;
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(view.motion_capture.remaining_at(now).unwrap_or_default());
        }
    }

    pub(in crate::bigpicture) fn message(&self, fresh: Option<&LayoutGyroBiasReadback>) -> String {
        match self.status {
            LayoutGyroState::Sampling => match self.cal.state() {
                CalibrationState::Sampling { collected, target, .. } =>
                    t!("Keep the controller still · {collected}/{target}", collected = collected, target = target),
                _ => t!("Waiting for live motion input").into(),
            },
            LayoutGyroState::Applied => layout_gyro_applied_caption(
                &self.scope, self.cal.bias(), fresh.map(|readback| (&readback.scope, readback.bias)),
            ),
            LayoutGyroState::Lost => t!("The selected controller or motion source changed. Select it again.").into(),
            LayoutGyroState::TimedOut => t!("No new stationary motion samples. Retry calibration.").into(),
            LayoutGyroState::Rejected => t!("Gyro calibration could not be verified. Select the controller again.").into(),
        }
    }

    pub(in crate::bigpicture) fn sampling(&self) -> bool {
        self.status == LayoutGyroState::Sampling
    }

    pub(in crate::bigpicture) fn applied(&self) -> bool {
        self.status == LayoutGyroState::Applied
    }
}

/// A displayed success is a current observation, not permission to write.
/// Missing or late observations do not destroy a valid connection bias.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn layout_gyro_applied_caption<T: Eq>(
    scope: &T, applied: GyroBias, fresh: Option<(&T, GyroBias)>,
) -> String {
    if applied.calibrated && fresh.is_some_and(|(source, observed)| {
        source == scope && same_gyro_bias(applied, observed)
    }) {
        t!("Gyro calibrated and verified for this connection.").into()
    } else {
        t!("Gyro calibration is unavailable.").into()
    }
}

#[test]
fn w53_m43q_applied_caption_requires_fresh_readback_from_same_imu_generation() {
    use crate::bigpicture::steam_ui::controller::controller_calibration_paint::{
        gyro_calibration_pose_expiry, gyro_calibration_readback_for_frame,
    };

    let start = Instant::now();
    let ms = |n| start + Duration::from_millis(n);
    let bias = GyroBias { offset_deg_s: [0.25, -0.5, 0.125], calibrated: true };
    let changed = GyroBias { offset_deg_s: [0.25, -0.75, 0.125], ..bias };
    let applied_scope = ("pad-A", 10_u32);
    let rebound = ("pad-A", 11_u32);
    let other = ("pad-B", 10_u32);
    let cases = [
        (11, Some(10), Some((&applied_scope, bias)), true, true),
        (12, None, Some((&applied_scope, bias)), false, false),
        (13, Some(12), Some((&applied_scope, bias)), false, false),
        (21, Some(20), Some((&applied_scope, bias)), true, true),
        (22, Some(21), Some((&rebound, bias)), true, false),
        (23, Some(22), Some((&other, bias)), true, false),
        (24, Some(23), Some((&applied_scope, changed)), true, false),
        (173, Some(23), Some((&applied_scope, bias)), false, false),
        (175, Some(174), None, true, false),
        (176, Some(175), Some((&applied_scope, bias)), true, true),
    ];
    let mut floor = None;
    for (at, observed, readback, expected_lookup, verified) in cases {
        let pose = gyro_calibration_pose_expiry(
            &mut floor, observed.map(|stamp| (ms(stamp), ms(stamp + 150))), ms(at),
        );
        let mut lookup = false;
        let fresh = gyro_calibration_readback_for_frame(pose, ms(at), || {
            lookup = true;
            readback
        });
        assert_eq!(lookup, expected_lookup, "lookup at {at} ms");
        assert_eq!(
            layout_gyro_applied_caption(&applied_scope, bias, fresh),
            if verified { t!("Gyro calibrated and verified for this connection.") }
            else { t!("Gyro calibration is unavailable.") },
            "caption at {at} ms",
        );
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn layout_motion_failure(failure: Option<MotionFailure>) -> LayoutGyroState {
    match failure {
        Some(MotionFailure::Lost) => LayoutGyroState::Lost,
        Some(MotionFailure::Rejected) => LayoutGyroState::Rejected,
        _ => LayoutGyroState::TimedOut,
    }
}

#[cfg(test)]
#[test]
fn w44_layout_gyro_preserves_actual_motion_failure() {
    assert!(matches!(layout_motion_failure(Some(MotionFailure::Lost)),LayoutGyroState::Lost));
    assert!(matches!(layout_motion_failure(Some(MotionFailure::Rejected)),LayoutGyroState::Rejected));
    assert!(matches!(layout_motion_failure(Some(MotionFailure::TimedOut)),LayoutGyroState::TimedOut));
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn layout_gyro_invalid_at(
    now: Instant, started: Instant, last_observation: Option<Instant>,
    same_source: bool, disconnected: bool,
) -> Option<LayoutGyroState> {
    if disconnected || !same_source {
        Some(LayoutGyroState::Lost)
    } else if now.saturating_duration_since(started) > LAYOUT_GYRO_TIMEOUT
        || now.saturating_duration_since(last_observation.unwrap_or(started)) > LAYOUT_GYRO_SAMPLE_AGE
    {
        Some(LayoutGyroState::TimedOut)
    } else {
        None
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Drop for LayoutGyroCalibration {
    fn drop(&mut self) {
        // Only the UI's explicit, still-current tick can commit. A passive
        // callback already queued when Back was pressed cannot keep sampling.
        self.source.lock().unwrap_or_else(|e| e.into_inner()).0.retire_calibration();
        self.subscription = None;
    }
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
        let gate = gyro_calibration_gate(primary, active_targets.as_deref());
        let receipt = client::pads::native_gyro_activation_receipt(primary);
        let native_imu = receipt.as_ref().is_some_and(|r| r.allows_now(GyroActivation::AlwaysOn));
        let bias = (gate == GyroCalibrationGate::Ready)
            .then(|| gyro_calibration_snapshot(&primary.id)).flatten().map(|(_, bias)| bias);
        let cfg = client::pads::gyro_config();
        let failed = gyro_mapping_save_failed().load(std::sync::atomic::Ordering::Relaxed);
        out.push(gyro_calibration_row(cfg, gate, bias, failed, receipt.clone()));
        if gate == GyroCalibrationGate::Ready
            || (native_imu && matches!(gate, GyroCalibrationGate::NoTargetMotion { .. }))
        {
            // Configuration and actual activation capability remain separately
            // guarded, even when the native relative path is a candidate.
            out.extend(gyro_mapping_rows(receipt));
        }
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
    input_test_at_with_clock(bp, ui, theme, s, presses, swap, Instant::now(), Instant::now)
}

#[cfg(test)]
fn input_test_at(
    bp: &mut BigPicture, ui: &mut Ui, theme: &Theme, s: f32,
    presses: &[(Press, bool)], swap: bool, now: Instant,
) -> bool {
    input_test_at_with_clock(bp, ui, theme, s, presses, swap, now, || now)
}

fn scoped_gyro_bias(device: &str, scope: &GyroCalibrationScope) -> Option<GyroBias> {
    gyro_calibration_snapshot(device).filter(|(current, _)| current == scope).map(|(_, bias)| bias)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn same_gyro_bias(a: GyroBias, b: GyroBias) -> bool {
    a.calibrated == b.calibrated && a.offset_deg_s.map(f32::to_bits) == b.offset_deg_s.map(f32::to_bits)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn verified_gyro_clear(
    expected: GyroBias, mut current: impl FnMut() -> Option<GyroBias>, clear: impl FnOnce() -> bool,
) -> bool {
    expected.calibrated && current().is_some_and(|actual| same_gyro_bias(actual, expected))
        && clear() && current().is_some_and(|actual| same_gyro_bias(actual, GyroBias::default()))
}

/// A candidate in the local sampling accumulator is not an applied calibration.
/// Require the previous live value, one authorized write, and exact readback.
fn verified_gyro_candidate(
    prior: GyroBias, candidate: GyroBias, mut current: impl FnMut() -> Option<GyroBias>,
    apply: impl FnOnce() -> bool,
) -> bool {
    current() == Some(prior) && apply() && current() == Some(candidate)
}

#[cfg(test)]
#[test]
fn w52_layout_gyro_clear_reports_only_exact_same_bias_then_uncalibrated_readback() {
    use std::cell::Cell;
    let applied = GyroBias { calibrated: true, offset_deg_s: [0.0, -0.0, 0.0] };
    let current = Cell::new(Some(applied));
    let attempts = Cell::new(0);
    let clear = || {
        attempts.set(attempts.get() + 1);
        current.set(Some(GyroBias::default()));
        true
    };
    assert!(verified_gyro_clear(applied, || current.get(), clear));
    assert_eq!(attempts.get(), 1);
    assert!(!verified_gyro_clear(applied, || current.get(), || panic!("already cleared")));
    current.set(Some(GyroBias { calibrated: true, offset_deg_s: [0.0; 3] }));
    assert!(!verified_gyro_clear(applied, || current.get(), || panic!("signed zero changed")));
    current.set(Some(applied));
    assert!(!verified_gyro_clear(applied, || current.get(), || true), "a real clear readback is required");
    assert!(!verified_gyro_clear(applied, || current.get(), || { current.set(None); true }), "retired scope is not a clear receipt");
}

fn finish_gyro_sample(calibrator: &mut GyroCalibrator, sample: Option<[f32; 3]>, cancel: bool) -> Option<GyroBias> {
    if !matches!(calibrator.state(), CalibrationState::Sampling { .. }) {
        return None;
    }
    if cancel {
        calibrator.cancel();
        return None;
    }
    match calibrator.push_sample(sample?).ok()? {
        CalibrationSampleOutcome::Completed(bias) => Some(bias),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn w39_gyro_candidate_requires_prior_and_exact_authoritative_readback() {
        use std::cell::Cell;
        let prior=GyroBias {calibrated:true,offset_deg_s:[1.,2.,3.]};
        let candidate=GyroBias {calibrated:true,offset_deg_s:[4.,5.,6.]};
        let current=Cell::new(Some(prior));
        let writes=Cell::new(0);
        assert!(!verified_gyro_candidate(prior,candidate,||current.get(),||{writes.set(writes.get()+1);false}));
        assert_eq!(current.get(),Some(prior));
        assert_eq!(writes.get(),1);
        assert!(!verified_gyro_candidate(prior,candidate,||current.get(),||{writes.set(writes.get()+1);true}));
        assert_eq!(current.get(),Some(prior)); // ACK without readback is not completion
        current.set(None);
        assert!(!verified_gyro_candidate(prior,candidate,||current.get(),||{writes.set(writes.get()+1);true}));
        assert_eq!(writes.get(),2); // revoked scope cannot write
        current.set(Some(prior));
        assert!(verified_gyro_candidate(prior,candidate,||current.get(),||{writes.set(writes.get()+1);current.set(Some(candidate));true}));
        assert_eq!(current.get(),Some(candidate));
        assert_eq!(writes.get(),3);
    }

fn gyro_test_receipt(
    calibrator: &GyroCalibrator, bias: GyroBias, can_calibrate: bool, failure: Option<MotionFailure>,
) -> display::GyroCalUi {
    let state = if failure.is_some() { CalibrationState::Cancelled } else { calibrator.state() };
    let progress = if matches!(state, CalibrationState::Sampling { .. }) {
        calibrator.progress()
    } else {
        0.0
    };
    display::GyroCalUi { state, progress, bias, can_calibrate, failure }
}

impl BigPicture {
    /// Retire the exact old overlay before another surface may consume input.
    /// The observer's generation is the ARM launcher's actual producer id,
    /// not a name or slot. An unidentified or exclusive inspector never
    /// lends a guessed device to the passive release fence.
    pub(in crate::bigpicture) fn finish_input_test_boundary(&mut self, ctx: &Context) -> bool {
        self.settings.retire_selected_stick_readback();
        let Some(test) = self.settings.input_test.as_ref() else { return false; };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let source = {
            let view = test.shared.lock().unwrap_or_else(|e| e.into_inner());
            if test.read_only && test.pad.backend == "SDL3" {
                view.generation.filter(|g| *g != 0)
            } else {
                view.gyro_exit_retired_generation
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let source = { let _ = test; None };
        // The shared observer lock is no longer held before retiring the
        // producer batch or dropping the original subscription.
        let fallback = if test.read_only {
            let view = test.shared.lock().unwrap_or_else(|e| e.into_inner());
            view.fallback
        } else { None };
        // Only the input producer can verify fresh data. A historical stamp
        // may cancel its exact old held state, never authenticate replacement.
        super::super::input::retire_quicktest_batch(self, ctx, source, fallback);
        self.settings.controller_cache = None;
        self.settings.stop_input_test();
        true
    }

    pub(in crate::bigpicture) fn preempt_input_test_for_modal(&mut self, ctx: &Context) -> bool {
        super::controller::suspend_hidden_stick_readback(self, ctx);
        (self.pin_modal_open() || self.cloud_conflict.is_open()
            || self.activate_product.is_open() || self.launch_dialog)
            && self.finish_input_test_boundary(ctx)
    }
}

fn finish_input_test(bp: &mut BigPicture, ui: &Ui) {
    bp.finish_input_test_boundary(ui.ctx());
}

#[allow(clippy::too_many_arguments)]
fn input_test_at_with_clock(
    bp: &mut BigPicture, ui: &mut Ui, theme: &Theme, s: f32,
    presses: &[(Press, bool)], swap: bool, now: Instant,
    observation_clock: impl Fn() -> Instant,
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
            view.detail_visit.is_none() && (view.disconnected || view.live.is_none())
        });
        if lost && bp.page() == Page::Settings && bp.settings.section == CONTROLLER {
            focus_refresh(bp);
        }
        finish_input_test(bp, ui);
        return true;
    }

    let calibration_panel = current_controller_panel(bp) == Some(super::controller_wizard::Panel::Tests)
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings);
    let (mut view, pad_probe, pad_back, observation_now) = {
        let test = bp.settings.input_test.as_ref().unwrap();
        let fallback = test.shared.lock().unwrap_or_else(|e| e.into_inner()).fallback;
        let fallback_current = fallback.is_none_or(|stamp| client::pads::fallback_quicktest_current(stamp).is_some());
        if fallback.is_some() { ui.ctx().request_repaint_after(Duration::from_millis(100)); }
        let mut reader = test.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !fallback_current && reader.fallback == fallback {
            reader.retire_selected_observation(&test.pad, swap, observation_clock());
        }
        // A publication may arrive after the frame's action clock. Sample its
        // clock inside this acquisition and do not draw an expired generation
        // even when no controller observation has woken the reader yet.
        let observed_at = observation_clock();
        let bound = reader.bound.as_deref().unwrap_or(&test.pad);
        let generation_lost = (reader.pins_selected_generation() || reader.generation.is_some())
            && !reader.selected_generation_current(reader_generation(&bound.id));
        if !reader.disconnected && (generation_lost || reader.detail_visit.as_ref().is_some_and(|visit| {
            !visit.matches_generation(&test.pad.id, client::ActionSetSummary::input_action_device_generation)
        })) {
            reader.retire_selected_observation(&test.pad, swap, observed_at);
        }
        let edge = std::mem::take(&mut reader.probe_key_edge);
        let back = std::mem::take(&mut reader.motion_back);
        (reader.clone(), edge, back, observed_at)
    };
    let details_host_live = view.detail_visit.as_ref().map_or(calibration_panel, |visit| {
        visit.matches_host(bp, ui.ctx())
    });
    let host_lost = view.detail_visit.is_none() && view.host.is_some_and(|origin| {
        !view.wizard_host_current(TestRequest::current_wizard_visit(bp, ui.ctx()))
            || !super::controller::controller_calibration_scope(bp)
            || !origin.allows_panel(current_controller_panel(bp))
            || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
    });
    if host_lost || (view.details.is_some() && !details_host_live) {
        finish_input_test(bp, ui);
        return true;
    }
    let gyro_recovery_at = view.gyro_exit_recovery_at(observation_now)
        .filter(|at| view.gyro_exit_explicit_at != Some(*at));
    if let Some(remaining) = view.gyro_exit_wait_source()
        .and_then(|source| source.remaining(observation_now)).filter(|remaining| !remaining.is_zero()) {
        ui.ctx().request_repaint_after(remaining);
    }
    if matches!(view.host, Some(TestOrigin::WizardObserve | TestOrigin::WizardGyro)) && !view.disconnected {
        if let Some(remaining) = view.wizard_input_remaining(observation_now) {
            ui.ctx().request_repaint_after(remaining);
        } else {
            // Keep the reselect/Back path, but do not paint expired ranges,
            // tested buttons or a hold indicator as current observations.
            view.clear_wizard_input_feedback();
        }
    }
    if view.button_test_root() && !view.disconnected {
        if let Some(remaining) = view.button_input_remaining(observation_now) {
            ui.ctx().request_repaint_after(remaining);
        } else {
            // Do not invent a neutral sample or retain an illuminated key
            // when the native reader has ceased publishing.
            view.clear_input_display();
            view.seen = Buttons::default();
            view.opening = None;
        }
    }
    let test = bp.settings.input_test.as_mut().unwrap();
    let current_calibration = client::controller_settings().calibration;
    let presented_report = view.gyro_report;
    let previous_scope = test.gyro_scope.clone();
    if test._subscription.is_some() {
        if let Some(delay) = view.refresh_motion_display(observation_now) {
            ui.ctx().request_repaint_after(delay);
        }
        test.calibration = current_calibration.clamped();
    }
    if let Some(bound) = &view.bound && test.pad.id != bound.id {
        test.pad.id.clone_from(&bound.id);
        test.pad.has_gyro = bound.has_gyro;
    }
    // Only the actual currently matching backend scope may supply a bias.
    // In particular, a candidate rejected on the final write is not readback.
    let backend = (!test.read_only && view.gyro_scope.is_some()).then(||view.bound.as_ref()
        .and_then(|pad|gyro_calibration_snapshot(&pad.id))).flatten();
    let scope_replaced = previous_scope.as_ref().zip(backend.as_ref())
        .is_some_and(|(previous, (current, _))| previous != current);
    let active = backend.filter(|(scope, _)| view.gyro_scope.as_ref() == Some(scope));
    let (scope, actual_bias)=active.map_or((None,GyroBias::default()),|(scope,bias)|(Some(scope),bias));
    let scope_lost=test.gyro_scope.is_some() && test.gyro_scope!=scope;
    let was_sampling=matches!(test.gyro_calibrator.state(),CalibrationState::Sampling{..});
    if !test.read_only && view.host == Some(TestOrigin::WizardGyro) && view.disconnected && was_sampling {
        view.gyro_sampling_disconnected = true;
    }
    if test.gyro_scope!=scope || (!was_sampling && test.gyro_calibrator.bias()!=actual_bias) {
        test.gyro_scope=scope;
        test.gyro_calibrator=GyroCalibrator::with_prior_bias(test.gyro_scope.is_some(),actual_bias);
    }
    let back_key = presses.iter().any(|(p, key)| *p == Press::B && *key);
    let fresh_escape = if view.host == Some(TestOrigin::WizardGyro) {
        // Launcher keyboard routing may already have consumed the processed
        // event. Use the original key edges, including any earlier held Esc.
        let (down, edge) = ui.input(|input| {
            let mut down = view.gyro_exit_escape_down;
            let mut edge = false;
            for event in &input.raw.events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed, repeat, modifiers, .. } = event {
                    edge |= *pressed && !down && !*repeat && modifiers.is_none();
                    down = *pressed;
                }
            }
            (input.keys_down.contains(&egui::Key::Escape), edge)
        });
        if down != view.gyro_exit_escape_down {
            test.shared.lock().unwrap_or_else(|e| e.into_inner()).gyro_exit_escape_down = down;
        }
        gyro_recovery_at.is_some() && ui.is_enabled() && back_key && edge
    } else { false };
    if back_key && view.button_test_root() {
        test.shared.lock().unwrap_or_else(|e| e.into_inner()).button_exit_explicit = true;
    }
    test.leaving |= view.exit || back_key || wizard_disconnect_exit(test.read_only,view.host,view.disconnected);
    let mut failure = view.motion_capture.failure_at(observation_now);
    if was_sampling && (scope_lost || !view.motion_capture.is_live_at(observation_now)) {
        let replaced = view.disconnected || scope_replaced || (scope_lost && test.gyro_scope.is_some());
        failure = Some(gyro_interruption(&view.motion_capture, observation_now, replaced));
    }
    let can_calibrate = !test.read_only && !test.leaving && !pad_back && !view.disconnected
        && !view.back_blocks_selected() && test.gyro_scope.is_some()
        && view.gyro_report.is_some_and(|stamp| stamp.is_fresh_at(observation_now));
    let gyro_ui = (!test.read_only).then(||
        gyro_test_receipt(&test.gyro_calibrator, actual_bias, can_calibrate, failure));
    // Never derive device feedback from game/UI rumble or from the entry
    // calibration snapshot. Permission loss also clears the old timer.
    let enabled = current_calibration.rumble_enabled && view.bound.as_ref().is_none_or(|pad|
        client::pads::haptics::diagnostic_rumble_enabled(pad.vendor, pad.product, &pad.name));
    let endpoint = !view.disconnected && view.has_rumble && view.live.is_some()
        && view.transport.is_some() && test._subscription.is_some()
        && view.bound.as_ref().is_some_and(|p| owned_target(p).is_none_or(profile_allows_probe));
    if !enabled || !endpoint || test.leaving || pad_back || view.back_blocks_selected() {
        test.shared.lock().unwrap_or_else(|e| e.into_inner()).retire_probe();
        view.retire_probe();
    }
    let age = view.last_probe.map(|at| observation_now.saturating_duration_since(at));
    let feedback = view.details.is_none().then(|| recent_probe_feedback(age, view.pulse_requested, ||
        view.probe_ticket.as_ref().and_then(|ticket| ticket.feedback(observation_now)))).flatten();
    if feedback.is_none() && age.is_some_and(|age| age < PROBE_RECEIPT_TTL)
        && let Some(ticket) = &view.probe_ticket
    {
        // A ticket can be revoked after an already-painted snapshot. Retire
        // the counter only if the reader still owns this same request.
        let mut current = test.shared.lock().unwrap_or_else(|e| e.into_inner());
        if current.probe_ticket.as_ref() == Some(ticket) { current.retire_probe(); }
        drop(current);
        view.retire_probe();
    } else if let Some(delay) = probe_repaint_after(age, feedback) {
        ui.ctx().request_repaint_after(delay);
    }
    let pending = feedback == Some(client::pads::haptics::PulseFeedback::Requested);
    let can_probe = !pending && probe_ready(test.read_only, test.leaving || view.back_blocks_selected(),
        endpoint, enabled, view.last_probe, observation_now);

    let actions = display::TestControls {
        gyro: gyro_ui,
        gyro_recovery_at,
        can_probe,
        probe_count: view.probe_count,
        probe_interval_ms: view.probe_interval_ms,
        receipt: ProbeReceipt::observed(endpoint, enabled, feedback),
    };
    let (clicked, calibrate_clicked, probe_clicked) = if let Some(detail) = &view.details {
        let fresh = (!test.leaving && !view.disconnected && view.bound.is_some())
            .then(|| detail.sample(observation_now)).flatten();
        if let Some((_, remaining)) = fresh {
            ui.ctx().request_repaint_after(remaining);
        }
        let (close, picked) = display::draw_read_only(ui, theme, s, &test.pad, &view,
            current_calibration, test.leaving, swap, detail.section, fresh.map(|(sample, _)| sample),
            detail.motion_capable(), fresh.is_some() && view.held.is_none());
        if let (Some(picked), Some(bound)) = (picked, &view.bound) {
            let mut current = test.shared.lock().unwrap_or_else(|e| e.into_inner());
            if current.select_detail_section(bound, detail.revision(), picked, observation_clock()) {
                ui.ctx().request_repaint();
            }
        }
        (close, false, false)
    } else {
        display::draw_with_gyro(ui, theme, s, &test.pad, &view, test.calibration,
            test.leaving, swap, Some(actions))
    };
    let keyboard_probe = presses.iter().any(|(p, keyboard)| *keyboard && *p == Press::Y)
        && ui.input(|input| input.modifiers.is_none());
    if can_probe && !pad_back && !clicked && !calibrate_clicked && (probe_clicked || pad_probe || keyboard_probe)
        && let (Some(bound), Some(transport)) = (&view.bound, view.transport) {
        let allowed = test.shared.lock().unwrap_or_else(|e| e.into_inner()).can_consume_probe(&view);
        if allowed {
            let address = ProbeAddress { pad: (**bound).clone(), transport, generation: view.generation };
            // Repoll without holding the observer lock. If publication overtook
            // admission, retire only the just-admitted request, not the successor.
            let dispatched = address.request_test();
            let mut current = test.shared.lock().unwrap_or_else(|e| e.into_inner());
            if current.can_consume_probe(&view) {
                current.record_probe_attempt(observation_clock(), dispatched);
            } else if let Some(ticket) = dispatched {
                ticket.retire();
            }
            ui.ctx().request_repaint();
        }
    }
    if clicked || fresh_escape {
        let mut latest = test.shared.lock().unwrap_or_else(|e| e.into_inner());
        if view.button_test_root() { latest.button_exit_explicit = true; }
        if let Some(at) = gyro_recovery_at
            && latest.request_gyro_exit_recovery(&view, at, observation_clock()) {
            test.quiet_since = None;
            ui.ctx().request_repaint();
        }
        latest.retire_probe();
        test.leaving = true;
    }

    if !test.read_only {
        let mut reader = test.shared.lock().unwrap_or_else(|e| e.into_inner());
        let now = observation_clock();
        let report = reader.gyro_report;
        let generation_current = reader.bound.as_ref().is_some_and(|b| reader.generation == reader_generation(&b.id));
        let current = test.gyro_scope.is_some() && reader.gyro_scope == test.gyro_scope
            && wizard_gyro_selection_current(&view,&reader)
            && generation_current && !reader.disconnected && !reader.back_blocks_selected() && !reader.exit
            && report.is_some_and(|stamp| stamp.is_fresh_at(now));
        let cancel = test.leaving || pad_back || reader.motion_back || !current;
        if cancel {
            let had_attempt=reader.motion_capture.started()
                || matches!(test.gyro_calibrator.state(),CalibrationState::Sampling{..});
            _ = finish_gyro_sample(&mut test.gyro_calibrator, None, true);
            if test.leaving || pad_back || reader.motion_back {
                reader.motion_capture.stop();
            } else if had_attempt {
                let replaced = !generation_current || !same_gyro_controller(&view, &reader)
                    || previous_scope.as_ref().zip(reader.gyro_scope.as_ref()).is_some_and(|(a, b)| a != b)
                    || presented_report.zip(report).is_some_and(|(a, b)| b.is_fresh_at(now) && !a.same_stream(b));
                let reason = gyro_interruption(&reader.motion_capture, now, replaced);
                reader.motion_capture.retire(reason);
                ui.ctx().request_repaint();
            }
        } else if calibrate_clicked && can_calibrate {
            // An explicit retry seeds from the live scope, never from a local
            // candidate or the last generation. Recheck under the reader lock.
            let prior=reader.bound.as_ref().zip(test.gyro_scope.as_ref())
                .and_then(|(device,scope)|scoped_gyro_bias(&device.id,scope));
            if let Some(prior)=prior {
                test.gyro_calibrator=GyroCalibrator::with_prior_bias(true,prior);
                if reader.motion_capture.start(report, now) && test.gyro_calibrator.start().is_ok() {
                    ui.ctx().request_repaint();
                } else { reader.motion_capture.retire(MotionFailure::Lost); }
            } else {
                _ = finish_gyro_sample(&mut test.gyro_calibrator, None, true);
                reader.motion_capture.retire(MotionFailure::Lost);
                ui.ctx().request_repaint();
            }
        } else if matches!(test.gyro_calibrator.state(), CalibrationState::Sampling { .. }) {
            if !reader.motion_capture.is_live_at(now) {
                let reason=reader.motion_capture.failure_at(now).unwrap_or(MotionFailure::Lost);
                _ = finish_gyro_sample(&mut test.gyro_calibrator, None, true);
                reader.motion_capture.retire(reason);
                ui.ctx().request_repaint();
            } else if let Some(sample) = reader.motion_capture.take(now) {
                let prior=test.gyro_calibrator.bias();
                if let Some(bias) = finish_gyro_sample(&mut test.gyro_calibrator, Some(sample), false) {
                    let device=reader.bound.as_ref().map(|device|device.id.as_str());
                    let scope=test.gyro_scope.as_ref();
                    let applied=reader.motion_capture.is_live_at(observation_clock())
                        && wizard_gyro_selection_current(&view,&reader)
                        && device.zip(scope).is_some_and(|(device,scope)| {
                            let same_generation=||view.host!=Some(TestOrigin::WizardGyro)
                                || reader_generation(device)==reader.generation;
                            same_generation() && verified_gyro_candidate(prior,bias,
                                ||scoped_gyro_bias(device,scope),||apply_gyro_calibration(scope,bias))
                                && same_generation()
                        });
                    if applied { reader.motion_capture.stop(); }
                    else {
                        // Keep only the last authoritative bias of this scope.
                        // A replacement receives no old bias, and a failed
                        // candidate cannot be displayed as completed.
                        let readback=device.zip(scope).and_then(|(device,scope)|scoped_gyro_bias(device,scope));
                        test.gyro_calibrator=GyroCalibrator::with_prior_bias(readback.is_some(),
                            readback.unwrap_or_default());
                        if readback.is_none() { test.gyro_scope=None; }
                        reader.motion_capture.retire(MotionFailure::Rejected);
                    }
                }
                ui.ctx().request_repaint();
            } else {
                // A stable/unchanged UI is not motion evidence. Still wake for
                // capture expiry even if the reader stops publishing.
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            }
        }
    }
    // Drain the launcher queue and key/pointer releases. The host reader
    // suppresses held controls individually until neutral, so a drifting
    // stick or a broken trigger cannot trap the user in the tester.
    let input_clear = presses.is_empty() && ui.input(|i| i.keys_down.is_empty() && !i.pointer.any_down());
    let (ready, lost, quiet_now) = if view.button_test_root() {
        test.button_exit_barrier(&observation_clock, input_clear)
    } else if view.details.is_some() || view.host.is_some_and(TestOrigin::pins_instance) {
        test.calibration_exit_barrier(&observation_clock, input_clear, swap)
    } else {
        let held_selected_back = test.read_only && view.exit && view.live.as_ref().is_some_and(|live| {
            live.raw_buttons & (if swap { 0x1000 } else { 0x2000 }) != 0
        });
        (test.quiet(now, input_clear && !held_selected_back),
            view.disconnected || view.live.is_none(), now)
    };
    if ready {
        if lost && !test.read_only && view.host == Some(TestOrigin::WizardGyro)
            && (view.gyro_sampling_disconnected || (was_sampling
                && !matches!(test.gyro_calibrator.state(), CalibrationState::Completed)))
            && let Some(visit) = view.wizard_visit
        {
            let key = wizard_gyro_cancel_key(ui.ctx());
            ui.ctx().data_mut(|data| data.insert_temp(key, visit));
        }
        if let Some(visit) = &view.detail_visit {
            visit.restore_focus(bp, ui.ctx(), lost);
        } else if lost {
            focus_refresh(bp);
            if view.button_test_root() || view.host.is_some_and(TestOrigin::pins_instance) {
                // Restore Refresh, never a replacement's recycled visual
                // focus, old scroll position, or queued press.
                bp.focus.take_press();
                bp.focus.by_pointer=false;
                bp.scroller("rows").pos=0.0;
            }
        } else if let Some(id) = view.rebound_focus {
            bp.focus.current = Some(id);
            bp.settings.last_focus = Some(id);
            bp.settings.rows_paused = None;
        }
        finish_input_test(bp, ui);
    } else if test.leaving {
        // Wake once to finish the release barrier. Held buttons and further
        // movement are already covered by event-driven repaint requests.
        if let Some(since) = test.quiet_since {
            ui.ctx()
                .request_repaint_after(QUIET.saturating_sub(quiet_now.saturating_duration_since(since)));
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
        pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() },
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
        analog: Some(details::Side::pair_from_live(&input)),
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
        quiet_detail_epoch: None,
        quiet_detail_revision: None,
        calibration: PadCalibration {
            left_deadzone: 0.20,
            right_deadzone: 0.20,
            trigger_threshold: 0.18,
            gyro_enabled: true,
            ..Default::default()
        },
        gyro_calibrator: GyroCalibrator::new(true),
        gyro_scope: None,
        read_only: false,
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use client::{ConnectionKind, ControllerFamily};

    #[test]
    fn ui_w14_layout_gyro_selection_never_retargets_a_same_name_or_transport_change() {
        let original = detected("pad-1", "Twin", "SDL3", 0);
        let mut second = original.clone();
        second.id = "pad-2".into();
        let choice = LayoutGyroChoice {
            device: Device::from(&original), transport: original.connection, generation: None,
            label: "Twin".into(), unavailable: None,
        };
        assert_eq!(choice.selected(&DetectionSnapshot {
            controllers: vec![second.clone(), original.clone()], ..Default::default()
        }).map(|p| p.id.as_str()), Some("pad-1"));
        assert!(choice.selected(&DetectionSnapshot {
            controllers: vec![second], ..Default::default()
        }).is_none());
        let mut changed = original;
        changed.connection = ConnectionKind::Wireless;
        if changed.connection != choice.transport {
            assert!(choice.selected(&DetectionSnapshot {
                controllers: vec![changed], ..Default::default()
            }).is_none());
        }
    }

    #[test]
    fn ui_w14_layout_gyro_without_fresh_samples_or_the_original_generation_never_commits() {
        let now = Instant::now();
        let still_fresh = now + Duration::from_millis(100);
        assert!(layout_gyro_invalid_at(still_fresh, now, Some(still_fresh), true, false).is_none());
        assert!(matches!(layout_gyro_invalid_at(still_fresh, now, Some(still_fresh), false, false),
            Some(LayoutGyroState::Lost)));
        assert!(matches!(layout_gyro_invalid_at(still_fresh, now, Some(still_fresh), true, true),
            Some(LayoutGyroState::Lost)));
        let expired = now + LAYOUT_GYRO_SAMPLE_AGE + Duration::from_millis(1);
        assert!(matches!(layout_gyro_invalid_at(expired, now, None, true, false),
            Some(LayoutGyroState::TimedOut)));
        assert!(matches!(layout_gyro_invalid_at(expired, now, Some(now), true, false),
            Some(LayoutGyroState::TimedOut)));
    }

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
            live: LiveInput { raw_buttons,
                pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() },
                ..Default::default() },
        }
    }

    fn odin_deck(id: &str) -> DetectedController {
        let mut pad = detected(id, "Odin Deck", "SDL3", 0);
        pad.vendor_id = 0x28de;
        pad.product_id = 0x1205;
        pad.has_rumble = true;
        pad.has_gyro = true;
        pad
    }

    #[test]
    fn probe_requires_live_enabled_writer_and_rearms_after_cooldown() {
        let at = Instant::now();
        assert!(probe_ready(false, false, true, true, None, at));
        assert!(!probe_ready(false, false, true, true, Some(at), at + Duration::from_millis(599)));
        assert!(probe_ready(false, false, true, true, Some(at), at + PROBE_COOLDOWN));
        for (read_only, leaving, endpoint, enabled) in [(true,false,true,true),
            (false,true,true,true), (false,false,false,true), (false,false,true,false)] {
            assert!(!probe_ready(read_only, leaving, endpoint, enabled, None, at));
        }
        let mut pad = odin_deck("sdl-1#ip=odin-0");
        let device = Device::from(&pad);
        let mut view = View::default();
        for (bits, edge) in [(0x8000,false), (0,false), (0x8400,false),
                             (0x8000,false), (0,false), (0x8000,true), (0x8000,false)] {
            pad.live.raw_buttons = bits;
            view.ingest_pads(&device, std::slice::from_ref(&pad), false, at);
            assert_eq!(std::mem::take(&mut view.probe_key_edge), edge);
        }
    }

    #[test]
    fn both_skins_show_only_dispatched_probe_sequences_for_the_live_endpoint() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use std::cell::Cell;
        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            let ctx = Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            let pad = odin_deck("test#ip=odin-0");
            let address = ProbeAddress::from(&pad);
            let pads = std::slice::from_ref(&pad);
            let at = Instant::now();
            let sends = Cell::new(0);
            let dispatch = |elapsed, enabled| address.request_with(
                &ctx, at + Duration::from_millis(elapsed), pads, enabled,
                |p| { assert_eq!(p.id, pad.id); sends.set(sends.get() + 1); Some(ProbeTicket::Recorded) },
            );
            let first = dispatch(0, true).unwrap();
            assert_eq!((first.count, first.interval_ms), (1, None));
            assert!(dispatch(599, true).is_none());
            assert!(dispatch(600, false).is_none());
            let second = dispatch(600, true).unwrap();
            assert_eq!((second.count, second.interval_ms, sends.get()), (2, Some(600), 2));
            let label = address.annotate(&ctx, "probe".into());
            assert_eq!(label, "probe (#2) · 600 ms");
            let snap = DetectionSnapshot { backend: "SDL3", controllers: vec![pad.clone()], note: None };
            let mut rows = device_rows(&BigPicture::default(), &snap, TestOrigin::ExistingRoot);
            annotate_test_rows(&ctx, &mut rows);
            assert!(rows.iter().any(|r| matches!(r, Row::Button { label, .. } if label.ends_with("(#2) · 600 ms"))));
            let mut view = View::default();
            view.ingest_pads(&address.pad, pads, false, at);
            view.record_probe_attempt(at, first.ticket);
            assert_eq!(view.probe_count, 1);
            view.record_probe_attempt(at + PROBE_COOLDOWN, second.ticket);
            assert_eq!((view.probe_count, view.probe_interval_ms), (2, Some(600)));
            let mut unplugged = view.clone();
            unplugged.ingest_pads(&address.pad, &[], false, at + PROBE_COOLDOWN);
            assert_eq!((unplugged.probe_count, unplugged.probe_interval_ms), (0, None));
            let mut wireless = pad.clone();
            wireless.connection = ConnectionKind::Wireless;
            view.ingest_pads(&address.pad, std::slice::from_ref(&wireless), false, at);
            assert_eq!((view.probe_count, view.probe_interval_ms), (0, None));
            ProbeAddress::reconcile(&ctx, std::slice::from_ref(&wireless));
            assert_eq!(address.tally(&ctx).count, 0);
            assert_eq!(dispatch(601, true).unwrap().count, 1);
            ProbeAddress::reconcile(&ctx, &[]);
            assert_eq!(address.annotate(&ctx, "probe".into()), "probe");
        }
    }

    #[test]
    fn probe_count_saturates_and_a_different_device_begins_at_one() {
        let ctx = Context::default();
        let at = Instant::now();
        let pad = odin_deck("old#ip=odin-0");
        let address = ProbeAddress::from(&pad);
        ctx.data_mut(|d| d.insert_temp(ProbeAddress::receipt_id(), (address.clone(),
            ProbeTally { count: u32::MAX, last: Some(at), ..ProbeTally::default() })));
        assert_eq!(address.request_with(&ctx, at + PROBE_COOLDOWN, std::slice::from_ref(&pad),
            true, |_| Some(ProbeTicket::Recorded)).unwrap().count, u32::MAX);
        let other = odin_deck("new#ip=odin-0");
        let next = ProbeAddress::from(&other);
        let tally = next.request_with(&ctx, at + PROBE_COOLDOWN, &[pad, other], true,
            |_| Some(ProbeTicket::Recorded)).unwrap();
        assert_eq!((tally.count, tally.interval_ms, address.tally(&ctx).count), (1, None, 0));
    }

    #[test]
    fn probe_receipts_do_not_turn_absent_feedback_into_physical_success() {
        use client::pads::haptics::PulseFeedback::*;
        assert_eq!(recent_probe_feedback(None, true, || panic!("no attempt")), None);
        assert_eq!(recent_probe_feedback(Some(PROBE_RECEIPT_TTL), true, || panic!("expired")), None);
        assert_eq!(recent_probe_feedback(Some(Duration::ZERO), false, || panic!("not queued")), Some(NotDelivered));
        assert_eq!(recent_probe_feedback(Some(Duration::ZERO), true, || None), None);
        assert_eq!(recent_probe_feedback(Some(PROBE_REQUEST_TTL), true, || None), None);
        for result in [Requested, DriverAccepted, NotDelivered] {
            assert_eq!(recent_probe_feedback(Some(PROBE_COOLDOWN), true, || Some(result)), Some(result));
        }
    }

    #[test]
    fn w51_replacement_never_inherits_an_armed_or_held_back_button() {
        let now = Instant::now();
        for (swap, back) in [(false, 0x2000), (true, 0x1000)] {
            let selected = detected("selected", "Pad", "SDL3", 0);
            let chosen = Device::from(&selected);
            let mut second = detected("same-id", "Twin", "SDL3", 0);
            let mut view = View::default();
            view.ingest_pads(&chosen, &[selected.clone(), second.clone()], swap, now);
            second.live.raw_buttons = back;
            view.ingest_pads(&chosen, &[selected.clone(), second.clone()], swap, now);
            assert!(view.held.is_some());
            second.connection = ConnectionKind::Wireless;
            view.ingest_pads(&chosen, &[selected.clone(), second.clone()], swap, now + HOLD);
            assert!(!view.exit && view.held.is_none() && !view.disconnected);
            second.live.raw_buttons = 0;
            view.ingest_pads(&chosen, &[selected.clone(), second.clone()], swap, now + HOLD);
            second.live.raw_buttons = back;
            view.ingest_pads(&chosen, &[selected.clone(), second.clone()], swap, now + HOLD);
            view.ingest_pads(&chosen, &[selected, second], swap, now + HOLD * 2);
            assert!(view.exit);
        }
    }

    #[test]
    fn w51_expired_generation_invalidates_input_probe_receipt_and_gyro_choice() {
        let now = Instant::now();
        let pad = odin_deck("w51-offline-reader");
        let chosen = Device::from(&pad);
        let pads = std::slice::from_ref(&pad);
        let mut view = View::default();
        view.ingest_pads(&chosen, pads, false, now);
        view.generation = Some(71);
        view.pulse_requested = true;
        view.ingest_pads(&chosen, pads, false, now);
        assert!(view.disconnected && view.live.is_none() && !view.pulse_requested);
        let address = ProbeAddress { generation: Some(71), ..ProbeAddress::from(&pad) };
        let ctx = Context::default();
        ctx.data_mut(|d| d.insert_temp(ProbeAddress::receipt_id(),
            (address.clone(), ProbeTally { count: 2, last: Some(now), ..ProbeTally::default() })));
        assert_eq!(address.tally(&ctx).count, 0);
        assert_eq!(address.dispatch::<()>(pads, true, |_| panic!("expired connection")), None);
        let choice = LayoutGyroChoice {
            device: chosen, generation: Some(71), transport: pad.connection,
            label: "Pad".into(), unavailable: None,
        };
        let snapshot = DetectionSnapshot { controllers: vec![pad], ..Default::default() };
        assert!(choice.selected(&snapshot).is_none());
    }

    #[test]
    fn w51_motion_display_expires_without_another_publication() {
        let now = Instant::now();
        let mut pad = odin_deck("w51-offline-motion");
        pad.live.has_motion = true;
        pad.live.raw_gyro_report = Some(client::pads::GyroReportStamp {
            source: client::pads::GyroReportSource::OdinEvdev,
            generation: 31, timestamp_ns: 17, received_at: now,
        });
        let mut reader = View { selected_back_only: true, ..View::default() };
        let chosen = Device::from(&pad);
        reader.ingest_pads(&chosen, std::slice::from_ref(&pad), false, now);
        let mut frame = reader.clone();
        let ttl = client::pads::GYRO_REPORT_MAX_AGE;
        assert_eq!(frame.refresh_motion_display(now), Some(ttl));
        assert!(frame.live.as_ref().unwrap().has_motion && frame.gyro_scope.is_none());
        assert_eq!(frame.refresh_motion_display(now + ttl), None);
        assert!(!frame.live.as_ref().unwrap().has_motion && frame.gyro_report.is_none());
        assert!(reader.gyro_report.is_some());
        // The first identical value after the display has expired must wake it.
        let stamp = pad.live.raw_gyro_report.as_mut().unwrap();
        stamp.timestamp_ns += 1;
        stamp.received_at = now + ttl;
        assert!(reader.ingest_pads(&chosen, &[pad], false, now + ttl));
    }

    #[test]
    fn w52_nearby_gyro_receipt_requires_stationary_reports_and_drops_full_bar_on_loss_or_reentry() {
        use client::pads::{GyroReportSource, GyroReportStamp, GYRO_REPORT_MAX_AGE};
        let now = Instant::now();
        let prior = GyroBias::default();
        let mut cal = GyroCalibrator::with_params(true, 2, 2.0);
        let mut cap = super::super::controller_wizard::MotionCapture::default();
        let stamp = |seq: u64| GyroReportStamp { source: GyroReportSource::OdinEvdev,
            generation: 17, timestamp_ns: seq, received_at: now + Duration::from_millis(seq - 1) };

        assert!(!cap.start(None, now));
        let unavailable = gyro_test_receipt(&cal, prior, false, cap.failure_at(now));
        assert_eq!(unavailable.progress, 0.0);
        assert!(!unavailable.can_calibrate);
        assert!(cap.start(Some(stamp(1)), now));
        assert!(cal.start().is_ok());
        assert!(finish_gyro_sample(&mut cal, cap.take(now), false).is_none()); // no count on click
        for (seq, sample) in [(2, [0.2, -0.3, 0.1]), (3, [75.0, 0.0, 0.0])] {
            let report = stamp(seq);
            cap.publish_scoped(Some(report), true, sample, report.received_at);
            assert!(finish_gyro_sample(&mut cal, cap.take(report.received_at), false).is_none());
            cap.publish_scoped(Some(report), true, sample, report.received_at);
            assert!(cap.take(report.received_at).is_none()); // duplicate must not complete
        }
        let sampling = gyro_test_receipt(&cal, prior, false, None);
        assert!(matches!(sampling.state, CalibrationState::Sampling { collected: 1, rejected_spikes: 1, .. }));
        assert_eq!(sampling.progress, 0.5);

        let expired = stamp(3).received_at + GYRO_REPORT_MAX_AGE;
        assert_eq!(gyro_interruption(&cap, expired, false), MotionFailure::TimedOut);
        assert_eq!(gyro_interruption(&cap, expired, true), MotionFailure::Lost);
        let expired_view = gyro_test_receipt(&cal, prior, false, Some(MotionFailure::TimedOut));
        assert_eq!((expired_view.state, expired_view.progress), (CalibrationState::Cancelled, 0.0));
        assert!(cap.take(expired).is_none());
        assert_eq!(cal.bias(), prior);

        // A new explicit attempt needs both new reports and exact runtime readback.
        let restart = GyroReportStamp { received_at: expired, timestamp_ns: 4, ..stamp(3) };
        assert!(cap.start(Some(restart), expired));
        assert!(cal.start().is_ok());
        let mut candidate = None;
        for step in 1..=2 {
            let at = expired + Duration::from_millis(step);
            cap.publish_scoped(Some(GyroReportStamp { timestamp_ns: 4 + step, received_at: at, ..restart }),
                true, [0.2, -0.3, 0.1], at);
            candidate = finish_gyro_sample(&mut cal, cap.take(at), false);
        }
        let candidate = candidate.expect("two independent stationary synthetic reports");
        let readback = std::cell::Cell::new(prior);
        assert!(!verified_gyro_candidate(prior, candidate, || Some(readback.get()), || true));
        assert!(verified_gyro_candidate(prior, candidate, || Some(readback.get()), || { readback.set(candidate); true }));
        let completed = gyro_test_receipt(&cal, readback.get(), true, None);
        assert_eq!(completed.state, CalibrationState::Completed);
        assert_eq!(completed.bias, candidate);
        let disconnected = gyro_test_receipt(&cal, prior, false, Some(MotionFailure::Lost));
        assert_eq!((disconnected.state, disconnected.progress), (CalibrationState::Cancelled, 0.0));
        let reentered = GyroCalibrator::with_prior_bias(true, readback.get());
        let next_visit = gyro_test_receipt(&reentered, readback.get(), true, None);
        assert_eq!((next_visit.state, next_visit.progress), (CalibrationState::Idle, 0.0));
        assert_eq!(next_visit.bias, candidate);
    }

    #[test]
    fn w52_retired_pulse_loses_its_timer_and_back_returns_to_refresh_not_to_a_twin() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        let now = Instant::now();
        let mut original = detected("w52-pulse-a", "Twin", "SDL3", 0);
        original.has_rumble = true;
        let mut replacement = original.clone();
        replacement.id = "w52-pulse-b".into();
        let chosen = Device::from(&original);
        let mut test = example();
        test.pad = chosen.clone();
        {
            let mut reader = test.shared.lock().unwrap();
            reader.ingest_pads(&chosen, std::slice::from_ref(&original), false, now);
            reader.record_probe_attempt(now, Some(ProbeTicket::Recorded));
            let painted = reader.clone();
            assert!(reader.can_consume_probe(&painted));

            original.live.raw_buttons = 0x2000;
            reader.ingest_pads(&chosen, &[original], false, now + Duration::from_millis(5));
            assert!(reader.last_probe.is_none() && reader.probe_ticket.is_none());
            assert!(!reader.can_consume_probe(&painted));

            reader.ingest_pads(&chosen, &[replacement], false, now + Duration::from_millis(10));
            assert!(reader.disconnected && reader.held.is_none());
            assert!(!reader.can_consume_probe(&painted));
            assert_eq!(reader.probe_count, 0);
        }
        let shared = test.shared.clone();
        bp.settings.input_test = Some(test);
        let theme = Theme::default();
        let mut step = |at, presses: &[(Press, bool)]| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(input_test_at(&mut bp, ui, &theme, 1.0, presses, false, at));
            });
            textures.finish(&mut output);
        };
        let back = now + Duration::from_millis(12);
        step(back, &[(Press::B, true)]);
        step(back + Duration::from_millis(1), &[]);
        step(back + Duration::from_millis(1) + QUIET, &[]);
        assert!(bp.settings.input_test.is_none() && shared.lock().unwrap().retired);
        let refresh = Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()));
        assert_eq!(bp.focus.current, Some(refresh));
    }

    #[test]
    fn w52_quicktest_higher_modal_preempts_observer_and_retires_old_frame_once() {
        use crate::bigpicture::{cloud_conflict::DriveLocation, focus_arbitrator::ForegroundLayer,
            pin_modal::PinModalPurpose};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct ObserverDrop(Arc<AtomicUsize>);
        impl Drop for ObserverDrop {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::Relaxed); }
        }
        for kind in 0..4 {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            let mut test = example();
            test.read_only = true;
            let reader = test.shared.clone();
            {
                let mut view = reader.lock().unwrap();
                view.host = Some(TestOrigin::CalibrationReadOnly);
                view.generation = Some(11);
            }
            let drops = Arc::new(AtomicUsize::new(0));
            test._subscription = Some(Box::new(ObserverDrop(drops.clone())));
            bp.settings.input_test = Some(test);
            assert!(!bp.preempt_input_test_for_modal(&ctx));
            match kind {
                0 => bp.open_pin_modal(PinModalPurpose::Unlock, 500),
                1 => bp.cloud_conflict.open_manual(42, 440, std::path::PathBuf::from("synthetic-only"),
                    model::CloudReport {
                        app_id: 440, finished: 200,
                        conflicts: vec![model::CloudConflict {
                            name: "synthetic.dat".into(), local_time: 100, local_size: 1024,
                            cloud_time: 0, cloud_size: 0,
                        }],
                        review: Some(Arc::new(())), ..Default::default()
                    }, DriveLocation::Internal, ctx.cumulative_frame_nr()),
                2 => bp.activate_product.open(42, ctx.cumulative_frame_nr()),
                _ => bp.launch_dialog = true,
            }
            bp.sync_modal_focus_arbitration();
            assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
            let mut out = ctx.run_ui(egui::RawInput {
                events: vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
                ..Default::default()
            }, |ui| {
                bp.queued.extend([Press::A, Press::B, Press::Move(crate::bigpicture::Dir::Down)]);
                bp.pointer_hint = Some(Press::A);
                assert!(bp.preempt_input_test_for_modal(&ctx));
                assert!(bp.settings.input_test.is_none() && reader.lock().unwrap().retired);
                assert_eq!(drops.load(Ordering::Relaxed), 1);
                assert!(bp.queued.is_empty() && bp.pointer_hint.is_none());
                assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { .. }))));
                assert!(crate::bigpicture::input::quicktest_boundary_frame(&ctx));
                assert!(!input_test_at(&mut bp, ui, &Theme::default(), 1.0, &[], false, Instant::now()));
                assert!(!bp.preempt_input_test_for_modal(&ctx));
            });
            textures.finish(&mut out);
            assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
            assert_eq!(drops.load(Ordering::Relaxed), 1);
            let mut next = ctx.run_ui(egui::RawInput::default(), |_| {
                assert!(!crate::bigpicture::input::quicktest_boundary_frame(&ctx));
                assert!(!bp.preempt_input_test_for_modal(&ctx));
            });
            textures.finish(&mut next);
        }
    }

    #[test]
    fn w51_gyro_tester_retires_when_its_wizard_is_no_longer_open() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Settings, 1.0);
        bp.settings.section = CONTROLLER;
        let test = example();
        let reader = test.shared.clone();
        reader.lock().unwrap().host = Some(TestOrigin::WizardGyro);
        bp.settings.input_test = Some(test);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(input_test_at(&mut bp, ui, &Theme::default(), 1.0, &[], false, Instant::now()));
        });
        textures.finish(&mut output);
        assert!(bp.settings.input_test.is_none() && reader.lock().unwrap().retired);
    }

    #[test]
    fn w52_dock_link_wizard_activation_fences_step_visit_and_same_name_replacement() {
        use super::super::{ActiveSkin, apply_live_skin_with_path, ControllerPanel,
            open_controller_panel, navigate_controller_panel};
        use super::super::controller::close_controller_calibration;
        let ctx = Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(open_controller_panel(&mut bp, ControllerPanel::WIZARD));
        let first = detected("synthetic-dock-old", "Twin", "SDL3", 0);
        let twin = detected("synthetic-dock-new", "Twin", "SDL3", 0);
        let request_for = |pad: &DetectedController, bp: &BigPicture| {
            let mut request = TestRequest::for_pad(pad, TestOrigin::WizardObserve, None);
            request.bind_wizard_visit(bp, &ctx);
            request
        };
        let old_left = request_for(&first, &bp);
        assert!(navigate_controller_panel(&mut bp, true));
        let focus = bp.focus.current;
        assert!(!activate_with(&mut bp, &ctx, old_left,
            || panic!("old left step must not read inventory"),
            |_| panic!("old left step must not start a reader")));
        assert_eq!(bp.focus.current, focus);
        let old_right = request_for(&first, &bp);
        assert!(navigate_controller_panel(&mut bp, false));
        assert!(navigate_controller_panel(&mut bp, true));
        assert!(!activate_with(&mut bp, &ctx, old_right,
            || panic!("reopened right step must not read inventory"),
            |_| panic!("prior visit must not start a reader")));
        let fresh = request_for(&first, &bp);
        assert!(fresh.wizard_visit.is_some_and(|visit|
            visit.admits(fresh.origin, TestRequest::current_wizard_visit(&bp, &ctx))));
        if !super::super::controller::native_source_required() {
            // Only the exact selected input instance may activate; an
            // equal-name replacement must yield refresh, not a new reader.
            assert!(activate_with(&mut bp, &ctx, fresh,
                || DetectionSnapshot { controllers: vec![twin.clone()], ..Default::default() },
                |_| panic!("same name is not the original device")));
            assert!(bp.settings.input_test.is_none());
            assert_eq!(bp.focus.current, Some(Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()))));
            let explicit = request_for(&twin, &bp);
            let row = explicit.row_id;
            assert!(activate_with(&mut bp, &ctx, explicit,
                || DetectionSnapshot { controllers: vec![twin, first], ..Default::default() },
                |_| example()));
            assert!(bp.settings.input_test.take().is_some());
            assert_eq!(bp.focus.current, Some(row));
        }
        let prior = request_for(&detected("synthetic-reopen", "Pad", "SDL3", 0), &bp);
        assert!(close_controller_calibration(&mut bp));
        assert!(open_controller_panel(&mut bp, ControllerPanel::WIZARD));
        assert!(navigate_controller_panel(&mut bp, true));
        assert!(!activate_with(&mut bp, &ctx, prior,
            || panic!("prior visit must not read inventory"),
            |_| panic!("prior visit must not start reader")));
    }

    #[test]
    fn w51_wizard_never_follows_a_different_primary_instance() {
        let now = Instant::now();
        let first = odin_deck("sdl-1#ip=odin-0");
        let next = odin_deck("sdl-2#ip=odin-0");
        let chosen = Device::from(&first);
        for origin in [TestOrigin::WizardObserve, TestOrigin::WizardGyro] {
            let mut view = View { host: Some(origin), selected_back_only: origin.read_only(), ..View::default() };
            view.ingest_pads(&chosen, std::slice::from_ref(&first), false, now);
            view.ingest_pads(&chosen, std::slice::from_ref(&next), false, now);
            assert!(view.disconnected && view.bound.is_none() && view.rebound_focus.is_none());
        }
    }

    #[test]
    fn w52_uinput_stick_wizard_retires_recycled_id_and_held_back() {
        let now = Instant::now();
        let selected = detected("recycled-slot", "Same model", "SDL3", 0);
        let chosen = Device::from(&selected);
        for (old, new) in [(Some(7), Some(8)), (Some(7), None), (None, Some(8))] {
            let mut view = View {
                host: Some(TestOrigin::WizardObserve),
                selected_back_only: true,
                transport: Some(selected.connection), generation: old, ..View::default()
            };
            let first = std::slice::from_ref(&selected);
            assert!(view.ingest_pads_with_generation(&chosen, first, false, now, |_| old));
            assert!(view.wizard_input_remaining(now).is_some());
            let mut twin = selected.clone();
            twin.live.raw_buttons = 0x2000;
            twin.live.raw_lx = 0.9;
            view.held = Some((chosen.id.clone(), now));
            let twin = std::slice::from_ref(&twin);
            assert!(view.ingest_pads_with_generation(&chosen, twin, false, now + HOLD, |_| new));
            assert!(view.disconnected && view.live.is_none() && view.wizard_input_observed_at.is_none());
            assert!(view.held.is_none() && view.armed.is_empty() && !view.exit);
            view.ingest_pads_with_generation(&chosen, twin, false, now + HOLD * 2, |_| new);
            assert!(view.disconnected && view.live.is_none() && !view.exit);
            let mut explicit = View {
                host: Some(TestOrigin::WizardObserve), selected_back_only: true,
                transport: Some(selected.connection), generation: new, ..View::default()
            };
            assert!(explicit.ingest_pads_with_generation(&chosen, twin, false, now + HOLD * 2, |_| new));
            assert!(explicit.live.is_some() && explicit.held.is_none() && !explicit.exit);
        }
    }

    #[test]
    fn w52_uinput_stick_wizard_sample_and_active_visit_do_not_outlive_proof() {
        use super::super::controller_wizard::{Panel, Step, WizardVisit};
        let now = Instant::now();
        let pad = detected("exact-slot", "Pad", "SDL3", 0);
        let chosen = Device::from(&pad);
        let panel = Some(Panel::Calibration(Step::LeftStick));
        let root = egui::ViewportId::ROOT;
        let visit = WizardVisit::capture(panel, 4, 6, root);
        let mut view = View {
            host: Some(TestOrigin::WizardObserve), wizard_visit: visit, selected_back_only: true,
            generation: Some(4), ..View::default()
        };
        assert!(view.wizard_host_current(visit));
        assert!(!view.wizard_host_current(WizardVisit::capture(panel, 4, 7, root)));
        assert!(!view.wizard_host_current(WizardVisit::capture(panel, 5, 6, root)));
        assert!(!view.wizard_host_current(WizardVisit::capture(
            Some(Panel::Calibration(Step::RightStick)), 4, 6, root,
        )));
        let pads = std::slice::from_ref(&pad);
        assert!(view.ingest_pads_with_generation(&chosen, pads, false, now, |_| Some(4)));
        assert_eq!(view.wizard_input_remaining(now), Some(details::MAX_SAMPLE_AGE));
        assert!(!view.ingest_pads_with_generation(
            &chosen, pads, false, now + Duration::from_millis(1), |_| Some(4),
        ));
        let expired = now + details::MAX_SAMPLE_AGE + Duration::from_millis(1);
        assert!(view.wizard_input_remaining(expired).is_none());
        assert!(view.ingest_pads_with_generation(&chosen, pads, false, expired, |_| Some(4)));
        assert!(view.wizard_input_remaining(expired).is_some());
        assert!(view.ingest_pads_with_generation(&chosen, &[], false, expired, |_| None));
        assert!(!view.ingest_pads_with_generation(&chosen, pads, false, expired, |_| Some(4)));
        assert!(view.disconnected && view.live.is_none());
    }

    #[test]
    fn w52_stick_wizard_input_gap_rebaselines_buttons_and_back_hold() {
        let now = Instant::now();
        let pad = detected("synthetic-stick-gap", "Pad", "SDL3", 0);
        let chosen = Device::from(&pad);
        let tick = Duration::from_millis(1);
        let half_hold = HOLD / 2;
        for swap in [false, true] {
            let back = if swap { 0x1000 } else { 0x2000 };
            let confirm = if swap { 0x2000 } else { 0x1000 };
            let mut view = View {
                host: Some(TestOrigin::WizardObserve), selected_back_only: true,
                transport: Some(pad.connection), generation: Some(7), ..View::default()
            };
            let publish = |view: &mut View, bits, at, generation| {
                let mut sample = pad.clone();
                sample.live.raw_buttons = bits;
                view.ingest_pads_with_generation(&chosen, &[sample], swap, at, |_| Some(generation));
            };
            publish(&mut view, confirm, now, 7);
            assert_eq!(view.seen.0, 0, "the entry Confirm is not tested");
            publish(&mut view, 0, now + tick, 7);
            let down = now + 2 * tick;
            publish(&mut view, back, down, 7);
            assert!(view.held.is_some());
            assert_eq!(view.seen.0, u32::from(back));

            // Paint expiry with no new physical release; cloned presentation
            // cannot leak an old highlight or mutate the observer.
            let resumed = down + HOLD;
            assert!(view.wizard_input_remaining(resumed).is_none());
            let mut painted = view.clone();
            painted.clear_wizard_input_feedback();
            assert!(painted.live.is_none() && painted.held.is_none() && painted.seen.0 == 0);
            assert!(view.held.is_some() && view.live.is_some());
            let revision = view.wizard_input_revision;
            publish(&mut view, back | confirm, resumed, 7);
            assert!(view.wizard_input_revision != revision);
            assert!(view.held.is_none() && !view.exit && view.armed.is_empty());
            assert_eq!(view.seen.0, 0, "the resumed held controls are baseline only");
            publish(&mut view, back, resumed + tick, 7);
            assert!(view.held.is_none() && !view.exit);

            // A new release and continuously observed hold really can exit;
            // its two half-hold observations each fit the freshness window.
            publish(&mut view, 0, resumed + 2 * tick, 7);
            let new_down = resumed + 3 * tick;
            publish(&mut view, back, new_down, 7);
            publish(&mut view, back, new_down + half_hold, 7);
            assert!(!view.exit);
            publish(&mut view, back, new_down + HOLD, 7);
            assert!(view.exit);
            publish(&mut view, back, new_down + HOLD + tick, 8);
            assert!(view.disconnected && view.live.is_none() && view.held.is_none());
            assert_eq!(view.seen.0, 0);
        }
    }

    #[test]
    fn w52_stick_wizard_waiting_and_lost_keep_only_visible_back_at_multiple_scales() {
        let pad = detected(
            "synthetic-stick-layout",
            &"Calibration controller with a long device display name ".repeat(8),
            "SDL3", 0,
        );
        let chosen = Device::from(&pad);
        for (width, height) in [(640.0, 360.0), (1280.0, 720.0)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            for scale in [1.0, 1.25, 1.5] {
                for disconnected in [false, true] {
                    let ctx = Context::default();
                    let mut textures = FrameTextures::default();
                    let view = View {
                        host: Some(TestOrigin::WizardObserve), selected_back_only: true,
                        disconnected, ..View::default()
                    };
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        assert_eq!(display::draw_with_gyro(
                            ui, &Theme::default(), scale, &chosen, &view,
                            PadCalibration::default(), false, false, None,
                        ), (false, false, false));
                    });
                    textures.finish(&mut output);
                    let back = ctx.read_response(Id::unique("close-controller-test")).unwrap();
                    assert!(back.rect.is_positive() && screen.contains_rect(back.rect));
                    assert!(ctx.read_response(Id::unique("pad-test-vibration")).is_none());
                    assert!(ctx.read_response(Id::unique("calibrate-gyro-drift")).is_none());
                }
            }
        }
    }

    #[test]
    fn w52_uinput_stick_wizard_quiet_cancel_rechecks_its_release_epoch() {
        let now = Instant::now();
        let pad = detected("stick-quiet", "Pad", "SDL3", 0);
        let mut test = example();
        test.pad = Device::from(&pad);
        test.read_only = true;
        test.leaving = true;
        test.shared = Arc::new(Mutex::new(View {
            host: Some(TestOrigin::WizardObserve), selected_back_only: true,
            transport: Some(pad.connection), ..View::default()
        }));
        let publish = |test: &Test, pressed: u16, at: Instant| {
            let mut sample = pad.clone();
            sample.live.raw_buttons = pressed;
            test.shared.lock().unwrap().ingest_pads_with_generation(
                &test.pad, std::slice::from_ref(&sample), false, at, |_| None,
            );
        };
        publish(&test, 0, now);
        assert!(!test.calibration_exit_barrier(|| now, true, false).0);
        publish(&test, 0x2000, now + Duration::from_millis(1));
        let release = now + Duration::from_millis(2);
        publish(&test, 0, release);
        // The latest axes look neutral, but the intervening press consumed
        // the old quiet window. Only a fresh quiet period may retire it.
        let deadline = now + QUIET;
        assert!(!test.calibration_exit_barrier(|| deadline, true, false).0);
        assert!(test.calibration_exit_barrier(|| deadline + QUIET, true, false).0);
        assert!(test.shared.lock().unwrap().retired);
    }

    #[test]
    fn w52_imu_active_reader_never_survives_a_new_gyro_visit() {
        use super::super::controller_wizard::{Panel, Step, WizardVisit};
        let panel = Some(Panel::Calibration(Step::Gyro));
        let viewport = egui::ViewportId::ROOT;
        let original = WizardVisit::capture(panel, 4, 7, viewport);
        let view = View { host: Some(TestOrigin::WizardGyro), wizard_visit: original, ..Default::default() };
        assert!(view.wizard_host_current(original));
        for next in [
            None,
            WizardVisit::capture(panel, 5, 7, viewport),
            WizardVisit::capture(panel, 4, 8, viewport),
            WizardVisit::capture(panel, 4, 7, egui::ViewportId::from_hash_of("other")),
            WizardVisit::capture(Some(Panel::Calibration(Step::Haptics)), 4, 7, viewport),
        ] {
            assert!(!view.wizard_host_current(next));
        }
        assert!(!View { wizard_visit: None, ..view }.wizard_host_current(original));
        assert!(View::default().wizard_host_current(None));
    }

    fn enter_synthetic_gyro_wizard(bp: &mut BigPicture, ctx: &Context) {
        use super::super::{
            ActiveSkin, ControllerPanel, apply_live_skin_with_path, navigate_controller_panel,
            open_controller_panel,
        };
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        assert!(open_controller_panel(bp, ControllerPanel::WIZARD));
        assert!(navigate_controller_panel(bp, true));
        assert!(navigate_controller_panel(bp, true));
        assert!(TestOrigin::WizardGyro.allows_panel(current_controller_panel(bp)));
    }

    fn gyro_request(
        bp: &BigPicture, ctx: &Context, inventory: &DetectionSnapshot, id: &str, generation: u32,
    ) -> TestRequest {
        let mut request = wizard_gyro_rows_with_target(bp, ctx, inventory, None).into_iter().find_map(|row| match row {
            Row::Button { act: Act::TestController(request), .. } if request.pad.id == id =>
                Some(request),
            _ => None,
        }).expect("visible production wizard row");
        // No real producer: inject only the synthetic generation on the
        // actual typed row and use the same bind/dispatch path as Settings.
        request.generation = Some(generation);
        assert!(request.bind_wizard_visit(bp, ctx));
        request
    }

    fn begin_synthetic_gyro(request: TestRequest) -> Test {
        let mut test = example();
        test.pad = request.pad;
        test
    }

    #[test]
    fn w53_settings_selectors_share_the_parent_caption_without_rebinding() {
        use super::super::{controller, gap3};
        let ctx = Context::default();
        let bp = BigPicture::default();
        let mut a = odin_deck("w53-gyro-twin-a");
        a.slot = Some(1);
        let mut b = a.clone();
        b.id = "w53-gyro-twin-b".into();
        b.slot = Some(0);
        let frame = |controllers| DetectionSnapshot { controllers, ..Default::default() };
        let read_typed = |rows: Vec<Row>| rows.into_iter().filter_map(|row| {
            let Row::Button { key, label, act, .. } = row else { return None };
            let Act::TestController(request) = &act else { return None };
            let (title, _) = gap3::controller_action_field(&key, &label, &act).unwrap();
            assert_eq!(label, format!("{} · {title}", t!("Test input")));
            let pad = if request.pad.id == a.id { &a } else {
                assert_eq!(request.pad.id, b.id);
                &b
            };
            assert!(request.pad.matches(pad));
            assert_eq!(request.transport, pad.connection);
            assert_eq!(key, controller_test_row_key(pad));
            assert_eq!(request.row_id, TestRequest::for_pad(pad, request.origin, None).row_id);
            Some((request.pad.id.clone(), title.to_owned()))
        }).collect::<Vec<_>>();
        for ordered in [[&b, &a], [&a, &b]] {
            let snapshot = frame(ordered.iter().map(|pad| (**pad).clone()).collect());
            let parent: Vec<_> = controller::personalized_inventory_cards(&ctx, &snapshot.controllers)
                .into_iter().map(|row| match row {
                    Row::Button { label, .. } | Row::Info { label, .. } => label,
                    _ => panic!("not an inventory card"),
                }).collect();
            let expected = ordered.map(|pad| (pad.id.clone(), format!(
                "#{} · {}", if pad.id == a.id { 1 } else { 2 }, pad.name,
            )));
            assert!(parent.iter().eq(expected.iter().map(|(_, title)| title)));
            let general = controller::controller_calibration_rows_with_context(&bp, &ctx, &snapshot);
            assert!(matches!(general.first(), Some(Row::Button { act: Act::BackControllerCalibration, .. })));
            assert!(matches!(general.last(), Some(Row::Button { key, .. }) if key == "ctrl-refresh"));
            assert_eq!(read_typed(general), expected);
            assert_eq!(read_typed(wizard_gyro_rows_with_target(&bp, &ctx, &snapshot, None)), expected);
        }
        let mut no_gyro = a.clone();
        no_gyro.has_gyro = false;
        let mut unaddressable = a.clone();
        unaddressable.id.clear();
        let only_b = [(b.id.clone(), format!("#2 · {}", b.name))];
        let gated = frame(vec![b.clone(), no_gyro]);
        assert_eq!(read_typed(wizard_gyro_rows_with_target(&bp, &ctx, &gated, None)), only_b);
        let unavailable = frame(vec![b.clone(), unaddressable]);
        let general = controller::controller_calibration_rows_with_context(&bp, &ctx, &unavailable);
        assert!(general.iter().any(|row| matches!(row, Row::Info { label, .. }
            if label == &format!("#1 · {}", a.name))));
        assert_eq!(read_typed(general), only_b);
        assert_eq!(read_typed(wizard_gyro_rows_with_target(&bp, &ctx, &unavailable, None)), only_b);
    }

    #[test]
    fn w53_settings_gyro_twins_keep_explicit_row_across_reorder() {
        let ctx = Context::default();
        let mut bp = BigPicture::default();
        enter_synthetic_gyro_wizard(&mut bp, &ctx);
        let a = odin_deck("w53-gyro-twin-a");
        let mut b = a.clone();
        b.id = "w53-gyro-twin-b".into();
        let frame = |controllers| DetectionSnapshot { controllers, ..Default::default() };
        let both = frame(vec![a.clone(), b.clone()]);
        let row_a = gyro_request(&bp, &ctx, &both, &a.id, 11);
        let row_b = gyro_request(&bp, &ctx, &both, &b.id, 22);
        assert_ne!(row_a.row_id, row_b.row_id);
        let b_row = row_b.row_id;
        assert!(activate_with_generation(&mut bp, &ctx, row_b, || both.clone(),
            begin_synthetic_gyro, |id| {
                assert_eq!(id, b.id);
                Some(22)
            }, || None));
        assert_eq!(bp.settings.input_test.take().unwrap().pad.id, b.id);
        assert_eq!(bp.focus.current, Some(b_row));

        let mut gated_a = a.clone();
        gated_a.has_gyro = false;
        let gated = frame(vec![gated_a, b.clone()]);
        let rows = wizard_gyro_rows_with_target(&bp, &ctx, &gated, None);
        assert_eq!(rows.iter().filter(|r| matches!(r, Row::Button { .. })).count(), 1);
        let surviving = gyro_request(&bp, &ctx, &gated, &b.id, 22);
        assert!(activate_with_generation(&mut bp, &ctx, surviving, || gated,
            begin_synthetic_gyro, |_| Some(22), || None));
        assert_eq!(bp.settings.input_test.take().unwrap().pad.id, b.id);

        let reordered = frame(vec![b.clone(), a.clone()]);
        let a_row = row_a.row_id;
        assert_eq!(gyro_request(&bp, &ctx, &reordered, &a.id, 11).row_id, a_row);
        assert!(activate_with_generation(&mut bp, &ctx, row_a, || reordered.clone(),
            begin_synthetic_gyro, |_| Some(11), || None));
        assert_eq!(bp.settings.input_test.take().unwrap().pad.id, a.id);
        assert_eq!(bp.focus.current, Some(a_row));

        let old_a = gyro_request(&bp, &ctx, &both, &a.id, 11);
        assert!(activate_with_generation(&mut bp, &ctx, old_a, || reordered,
            |_| panic!("stale selection was admitted"), |_| Some(33), || None));
        assert!(bp.settings.input_test.is_none());
        assert_eq!(bp.focus.current,
            Some(super::super::controller::controller_calibration_row_id("ctrl-refresh")));
    }

    #[test]
    fn w53_settings_gyro_sampling_disconnect_paints_cancel_outcome() {
        use client::pads::{GyroReportSource, GyroReportStamp};
        for (width, height, scale, retry) in [
            (900.0, 640.0, 1.0, false), (675.0, 510.0, 1.5, true),
        ] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            enter_synthetic_gyro_wizard(&mut bp, &ctx);
            let now = Instant::now();
            let a = odin_deck("w53-cancel-synthetic-a");
            let b = odin_deck("w53-cancel-synthetic-b");
            let prior = GyroBias { calibrated: true, offset_deg_s: [0.2, -0.1, 0.3] };
            let mut test = example();
            test.pad = Device::from(&a);
            test.gyro_calibrator = GyroCalibrator::with_prior_bias(true, prior);
            let mut view = View {
                host: Some(TestOrigin::WizardGyro), wizard_visit: TestRequest::current_wizard_visit(&bp, &ctx),
                transport: Some(a.connection), ..View::default()
            };
            view.ingest_pads_with_generation(&test.pad, std::slice::from_ref(&a), false, now, |_| None);
            let report = GyroReportStamp {
                source: GyroReportSource::OdinEvdev, generation: 1, timestamp_ns: 1, received_at: now,
            };
            assert!(view.motion_capture.start(Some(report), now));
            assert!(test.gyro_calibrator.start().is_ok());
            let sample_at = now + Duration::from_millis(2);
            let next = GyroReportStamp { timestamp_ns: 2, received_at: sample_at, ..report };
            view.motion_capture.publish_scoped(Some(next), true, [0.0; 3], sample_at);
            let sample = view.motion_capture.take(sample_at);
            assert!(sample.is_some());
            assert!(finish_gyro_sample(&mut test.gyro_calibrator, sample, false).is_none());
            assert!(matches!(test.gyro_calibrator.state(), CalibrationState::Sampling { collected: 1, .. }));

            let lost_at = sample_at + Duration::from_millis(2);
            let survivor = DetectionSnapshot { controllers: vec![b.clone()], ..Default::default() };
            let b_before = gyro_calibration_snapshot(&b.id);
            assert!(view.ingest_pads_with_generation(&test.pad, &survivor.controllers, false, lost_at, |_| None));
            assert!(view.disconnected && view.bound.is_none() && view.motion_capture.take(lost_at).is_none());
            let reader = Arc::new(Mutex::new(view));
            test.shared = reader.clone();
            bp.settings.input_test = Some(test);
            let mut render = |bp: &mut BigPicture, at| {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))),
                    ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
                let mut drew = false;
                let mut out = ctx.run_ui(input, |ui| {
                    drew = input_test_at(bp, ui, &Theme::default(), scale, &[], false, at);
                });
                textures.finish(&mut out);
                assert!(drew);
                out
            };
            let first = render(&mut bp, lost_at);
            assert!(first.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text.contains(display::gyro_cancelled_label()))));
            assert_eq!(bp.settings.input_test.as_ref().unwrap().gyro_calibrator.bias(), prior);
            assert!(bp.settings.input_test.as_ref().unwrap().gyro_scope.is_none());
            render(&mut bp, lost_at + QUIET);
            assert!(bp.settings.input_test.is_none() && reader.lock().unwrap().retired);
            assert_eq!(gyro_calibration_snapshot(&b.id), b_before);
            assert!(matches!(wizard_gyro_cancel_row(&bp, &ctx), Some(Row::Info { value, .. })
                if value == display::gyro_cancelled_label()));
            assert!(!bp.focus.take_press());

            if retry {
                let new_b = gyro_request(&bp, &ctx, &survivor, &b.id, 44);
                assert!(activate_with_generation(&mut bp, &ctx, new_b, || survivor,
                    begin_synthetic_gyro, |_| Some(44), || None));
                assert!(wizard_gyro_cancel_row(&bp, &ctx).is_none());
                assert_eq!(bp.settings.input_test.take().unwrap().pad.id, b.id);
            } else {
                assert!(super::super::navigate_controller_panel(&mut bp, true));
                assert!(super::super::navigate_controller_panel(&mut bp, false));
                assert!(wizard_gyro_cancel_row(&bp, &ctx).is_none());
            }
        }
    }

    #[test]
    fn m42b_gyro_touch_return_retires_pending_sample_and_old_visit_before_twin_reentry() {
        use super::super::{apply_controller_calibration_transition, navigate_controller_panel};
        use client::pads::{GyroReportSource, GyroReportStamp};

        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        enter_synthetic_gyro_wizard(&mut bp, &ctx);
        let a = odin_deck("m42b-wizard-return-a");
        let mut b = a.clone();
        b.id = "m42b-wizard-return-b".into();
        let both = DetectionSnapshot {
            controllers: vec![a.clone(), b.clone()], ..Default::default()
        };
        let original_b = gyro_request(&bp, &ctx, &both, &b.id, 22);
        let original_visit = original_b.wizard_visit;
        let mut first = gyro_request(&bp, &ctx, &both, &a.id, 11);
        assert_ne!(first.row_id, original_b.row_id);
        // Synthetic endpoints have no producer generation in the real UI
        // clock path. Admission still requires the exact endpoint and visit.
        first.generation = None;
        assert!(activate_with_generation(&mut bp, &ctx, first, || both.clone(), |request| {
            let mut test = example();
            test.shared = Arc::new(Mutex::new(View {
                host: Some(request.origin),
                wizard_visit: request.wizard_visit,
                transport: Some(request.transport),
                generation: request.generation,
                ..Default::default()
            }));
            test.pad = request.pad;
            test
        }, |_| None, || None));
        let (old_reader, old_pad) = {
            let test = bp.settings.input_test.as_ref().unwrap();
            (test.shared.clone(), test.pad.clone())
        };
        let now = Instant::now();
        let tick = Duration::from_millis(8);
        assert!(old_reader.lock().unwrap().ingest_pads_with_generation(
            &old_pad, &both.controllers, false, now, |_| None,
        ));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 640.0));
        let mut render = |bp: &mut BigPicture, at, events, presses| {
            let mut drew = false;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                drew = input_test_at_with_clock(bp, ui, &Theme::default(), 1.0, presses, false, at, || at);
            });
            textures.finish(&mut output);
            assert!(drew);
        };
        render(&mut bp, now, vec![], &[]);
        let point = ctx.read_response(Id::unique("close-controller-test")).unwrap().rect.center();
        let touch = |pressed| vec![
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(1),
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos: point,
                force: None,
            },
            egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let down = now + tick;
        let mut touch_down = vec![egui::Event::PointerMoved(point)];
        touch_down.extend(touch(true));
        render(&mut bp, down, touch_down, &[]);
        assert!(!bp.settings.input_test.as_ref().unwrap().leaving);

        // Queue the terminal observation immediately before the old visit's
        // actual touch release. This is an in-memory observation only; there
        // is no a/b runtime calibration scope and no real writer.
        let released = down + tick;
        let rate = [0.2, 0.1, -0.1];
        let baseline = GyroReportStamp {
            source: GyroReportSource::OdinEvdev, generation: 31, timestamp_ns: 1, received_at: down,
        };
        {
            let test = bp.settings.input_test.as_mut().unwrap();
            let mut cal = GyroCalibrator::with_params(true, 2, 15.0);
            cal.start().unwrap();
            assert!(finish_gyro_sample(&mut cal, Some(rate), false).is_none());
            assert!(matches!(cal.state(), CalibrationState::Sampling { collected: 1, .. }));
            test.gyro_calibrator = cal;
            let mut reader = old_reader.lock().unwrap();
            assert!(reader.motion_capture.start(Some(baseline), down));
            let final_report = GyroReportStamp { timestamp_ns: 2, received_at: released, ..baseline };
            reader.motion_capture.publish_scoped(Some(final_report), true, rate, released);
            let terminal = reader.motion_capture.clone().take(released);
            assert_eq!(terminal, Some(rate));
            let mut no_return = test.gyro_calibrator.clone();
            assert!(finish_gyro_sample(&mut no_return, terminal, false).is_some());
            assert!(matches!(no_return.state(), CalibrationState::Completed));
        }
        render(&mut bp, released, touch(false), &[(Press::A, false)]);
        let test = bp.settings.input_test.as_ref().unwrap();
        assert!(test.leaving, "the real Close response initiated return");
        assert!(matches!(test.gyro_calibrator.state(), CalibrationState::Cancelled));
        assert_eq!(test.gyro_calibrator.bias(), GyroBias::default());
        assert!(old_reader.lock().unwrap().motion_capture.take(released).is_none());
        assert!(gyro_calibration_snapshot(&a.id).is_none());
        assert!(gyro_calibration_snapshot(&b.id).is_none());

        // Only twin B remains and a controller word from it lands while the
        // old touch return is settling. It is not a replacement for A.
        b.live.raw_buttons = 0x2000;
        let late = released + tick;
        assert!(old_reader.lock().unwrap().ingest_pads_with_generation(
            &old_pad, std::slice::from_ref(&b), false, late, |_| None,
        ));
        render(&mut bp, late, vec![], &[(Press::A, false)]);
        assert!(bp.settings.input_test.is_some(), "late press must drain inside old overlay");
        render(&mut bp, late + tick, vec![], &[]);
        render(&mut bp, late + tick + QUIET, vec![], &[]);
        assert!(bp.settings.input_test.is_none());
        assert_eq!(TestRequest::current_wizard_visit(&bp, &ctx), original_visit);
        assert!(!bp.focus.take_press());
        assert_eq!(bp.focus.current, Some(super::super::controller::controller_calibration_row_id("ctrl-refresh")));
        assert!(wizard_gyro_cancel_row(&bp, &ctx).is_none(), "explicit return is not a later disconnect receipt");

        assert!(navigate_controller_panel(&mut bp, false));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(super::super::controller::controller_calibration_row_id("ctrl-rdz")));
        assert!(navigate_controller_panel(&mut bp, true));
        apply_controller_calibration_transition(&mut bp);
        assert_ne!(TestRequest::current_wizard_visit(&bp, &ctx), original_visit);
        assert!(!old_reader.lock().unwrap().ingest_pads_with_generation(
            &old_pad, &both.controllers, false, late + tick + QUIET + tick, |_| None,
        ));
        assert!(old_reader.lock().unwrap().retired);

        b.live.raw_buttons = 0;
        let replacement = DetectionSnapshot { controllers: vec![b.clone()], ..Default::default() };
        assert!(!activate_with_generation(&mut bp, &ctx, original_b, || replacement.clone(),
            |_| panic!("retired visit re-opened same-model controller"), |_| Some(22), || None));
        assert!(bp.settings.input_test.is_none());
        let new_b = gyro_request(&bp, &ctx, &replacement, &b.id, 22);
        let row = new_b.row_id;
        assert!(activate_with_generation(&mut bp, &ctx, new_b, || replacement,
            begin_synthetic_gyro, |_| Some(22), || None));
        let new_test = bp.settings.input_test.as_ref().unwrap();
        assert_eq!(new_test.pad.id, b.id);
        assert!(!Arc::ptr_eq(&old_reader, &new_test.shared));
        assert!(!new_test.shared.lock().unwrap().motion_capture.started());
        assert_eq!(bp.focus.current, Some(row));
    }

    #[test]
    fn w53_gyro_wizard_stale_input_hides_readings_and_allows_explicit_back() {
        use super::super::{ActiveSkin, apply_live_skin_with_path, ControllerPanel,
            open_controller_panel, navigate_controller_panel};
        let start = Instant::now();
        let tick = Duration::from_millis(1);
        for scale in [1.0_f32, 1.5] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            assert!(open_controller_panel(&mut bp, ControllerPanel::WIZARD));
            assert!(navigate_controller_panel(&mut bp, true));
            assert!(navigate_controller_panel(&mut bp, true));

            let mut pad = detected("w53-synthetic-gyro-silent", "Synthetic gyro controller", "SDL3", 0);
            pad.has_gyro = true;
            pad.live.raw_lx = 0.49;
            let mut test = example();
            test.pad = Device::from(&pad);
            let mut request = TestRequest::for_pad(&pad, TestOrigin::WizardGyro, None);
            request.bind_wizard_visit(&bp, &ctx);
            assert!(request.wizard_visit.is_some());
            let mut view = View {
                host: Some(TestOrigin::WizardGyro), wizard_visit: request.wizard_visit,
                transport: Some(pad.connection), ..View::default()
            };
            view.ingest_pads_with_generation(&test.pad, std::slice::from_ref(&pad), false, start, |_| None);
            pad.live.raw_buttons = 0x2000;
            let down = start + tick;
            view.ingest_pads_with_generation(&test.pad, std::slice::from_ref(&pad), false, down, |_| None);
            assert!(view.held.is_some() && !view.exit && view.seen.0 != 0);
            let expired = down + details::MAX_SAMPLE_AGE + tick;
            let mut resumed = view.clone();
            let revision = resumed.wizard_input_revision;
            resumed.ingest_pads_with_generation(&test.pad, &[pad], false, expired, |_| None);
            assert!(resumed.live.is_some() && resumed.held.is_none() && !resumed.exit);
            assert_eq!(resumed.seen.0, 0, "held on resume belongs only to the new baseline");
            assert_ne!(resumed.wizard_input_revision, revision);
            let reader = Arc::new(Mutex::new(view));
            test.shared = reader.clone();
            bp.settings.input_test = Some(test);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO,
                egui::vec2(1920.0 / scale, 1080.0 / scale));
            let mut render = |bp: &mut BigPicture, at, presses: &[(Press, bool)]| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    assert!(input_test_at_with_clock(bp, ui, &Theme::default(), scale, presses,
                        false, at, || at));
                });
                textures.finish(&mut out);
                out
            };
            let has_stick = |out: &egui::FullOutput| out.shapes.iter().any(
                |shape| matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.job.text.contains("X +0.49")));
            assert!(has_stick(&render(&mut bp, down, &[])));
            // A fresh physical hold still blocks even an explicitly requested return.
            render(&mut bp, down + tick, &[(Press::B, true)]);
            assert!(bp.settings.input_test.as_ref().unwrap().quiet_since.is_none());
            let still_held = render(&mut bp, down + QUIET + tick, &[]);
            assert!(has_stick(&still_held) && bp.settings.input_test.is_some());
            let waiting = render(&mut bp, expired, &[]);
            assert!(!has_stick(&waiting));
            assert!(!waiting.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text == t!("Raw"))));
            assert!(ctx.read_response(Id::unique("close-controller-test")).is_some());
            {
                let sampled = reader.lock().unwrap();
                // Rendering didn't publish neutral input or a disconnect.
                assert!(sampled.held.is_some() && !sampled.disconnected && !sampled.exit);
                assert_eq!(sampled.live.as_ref().unwrap().raw_buttons & 0x2000, 0x2000);
            }
            render(&mut bp, expired + QUIET - tick, &[]);
            assert!(bp.settings.input_test.is_some());
            render(&mut bp, expired + QUIET, &[]);
            assert!(bp.settings.input_test.is_none() && reader.lock().unwrap().retired);
            assert_eq!(current_controller_panel(&bp),
                Some(ControllerPanel::Calibration(super::super::controller_wizard::Step::Gyro)));
            assert!(!bp.focus.take_press());
        }
    }

    #[test]
    fn w53_gyro_physical_return_requires_the_accepted_sources_release() {
        let now = Instant::now();
        let tick = Duration::from_millis(1);
        let selected = detected("w53-gyro-selected", "Selected gyro pad", "SDL3", 0);
        let mut source = detected("w53-gyro-second-exit", "Other pad", "SDL3", 0);
        let mut test = example();
        test.pad = Device::from(&selected);
        test.shared = Arc::new(Mutex::new(View {
            host: Some(TestOrigin::WizardGyro), transport: Some(selected.connection),
            generation: Some(17), ..View::default()
        }));
        let publish = |source: &DetectedController, at| {
            test.shared.lock().unwrap().ingest_pads_with_generation(
                &test.pad, &[selected.clone(), source.clone()], false, at,
                |id| if id == selected.id.as_str() { Some(17) } else { Some(22) },
            );
        };
        publish(&source, now);
        let down = now + tick;
        source.live.raw_buttons = 0x2000;
        publish(&source, down);
        publish(&source, down + HOLD / 2);
        publish(&source, down + HOLD);
        let reader = test.shared.clone();
        {
            let view = reader.lock().unwrap();
            assert!(view.exit && !view.selected_back_held);
            assert_eq!(view.button_exit_source.as_ref().unwrap().address.pad.id, source.id);
        }
        // The selected pad looked neutral throughout, and the other one
        // has not released. Expired input is not release evidence.
        let late = down + HOLD + details::MAX_SAMPLE_AGE + tick;
        publish(&source, late);
        test.leaving = true;
        assert!(!test.calibration_exit_barrier(|| late, true, false).0);
        assert!(!test.calibration_exit_barrier(|| late + QUIET, true, false).0);
        // Only a new report from the exact accepted source admits the
        // quiet interval, even though the selected controller is neutral.
        source.live.raw_buttons = 0;
        let release = late + QUIET + tick;
        reader.lock().unwrap().ingest_pads_with_generation(
            &test.pad, &[selected, source], false, release,
            |id| if id == "w53-gyro-selected" { Some(17) } else { Some(22) },
        );
        assert!(!test.calibration_exit_barrier(|| release, true, false).0);
        assert!(test.calibration_exit_barrier(|| release + QUIET, true, false).0);
    }

    #[test]
    fn w53_gyro_accepted_back_can_be_overridden_only_by_fresh_explicit_action() {
        use super::super::{ActiveSkin, apply_live_skin_with_path, ControllerPanel,
            navigate_controller_panel, open_controller_panel};
        let tick = Duration::from_millis(1);
        // Include a secondary physical source, a same-source hold, and a
        // returning physical source that invalidates the first explicit action.
        for (touch, selected_source, resume, occluded, scale) in [
            (false, true, false, false, 1.0_f32),
            (true, false, false, false, 1.5),
            (false, false, true, false, 1.0),
            (false, false, false, true, 1.0),
        ] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            assert!(open_controller_panel(&mut bp, ControllerPanel::WIZARD));
            assert!(navigate_controller_panel(&mut bp, true));
            assert!(navigate_controller_panel(&mut bp, true));

            let mut selected = detected("w53-recovery-selected", "Synthetic gyro", "SDL3", 0);
            selected.has_gyro = true;
            let mut other = detected("w53-recovery-secondary", "Synthetic other", "SDL3", 0);
            let mut test = example();
            test.pad = Device::from(&selected);
            let pad = test.pad.clone();
            let mut request = TestRequest::for_pad(&selected, TestOrigin::WizardGyro, None);
            request.bind_wizard_visit(&bp, &ctx);
            let visit = request.wizard_visit.unwrap();
            let reader = Arc::new(Mutex::new(View {
                host: Some(TestOrigin::WizardGyro), wizard_visit: Some(visit),
                transport: Some(selected.connection), ..View::default()
            }));
            let publish = |selected: &DetectedController, other: &DetectedController, at| {
                reader.lock().unwrap().ingest_pads_with_generation(&pad,
                    &[selected.clone(), other.clone()], false, at,
                    |id| (id == other.id.as_str()).then_some(22));
            };
            let start = Instant::now();
            let down = start + tick;
            let held = down + HOLD;
            publish(&selected, &other, start);
            if selected_source { selected.live.raw_buttons = 0x2000; }
            else { other.live.raw_buttons = 0x2000; }
            for at in [down, down + HOLD / 2, held] { publish(&selected, &other, at); }
            {
                let current = reader.lock().unwrap();
                assert!(current.exit);
                assert!(current.button_exit_source.as_ref().unwrap().release == BackRelease::Pending);
            }
            test.shared = reader.clone();
            bp.settings.input_test = Some(test);

            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO,
                egui::vec2(1920.0 / scale, 1080.0 / scale));
            let mut render = |bp: &mut BigPicture, at, events: Vec<egui::Event>, physical_a| {
                let mut drew = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let mut presses: Vec<_> = crate::bigpicture::input::keyboard(ui.ctx(), false)
                        .into_iter().map(|press| (press, true)).collect();
                    if physical_a { presses.push((Press::A, false)); }
                    drew = input_test_at_with_clock(bp, ui, &Theme::default(), scale,
                        &presses, false, at, || at);
                });
                textures.finish(&mut out);
                assert!(drew);
            };
            let key = |pressed, repeat| egui::Event::Key {
                key: egui::Key::Escape, physical_key: None, pressed, repeat,
                modifiers: egui::Modifiers::NONE,
            };
            render(&mut bp, held, vec![], false);
            let point = ctx.read_response(Id::unique("close-controller-test")).unwrap().rect.center();
            let pointer = |pressed| egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let old_down = if touch { pointer(true) } else { key(true, false) };
            render(&mut bp, held + tick, vec![old_down], false);
            assert!(reader.lock().unwrap().gyro_exit_explicit_at.is_none());

            let stale = held + details::MAX_SAMPLE_AGE;
            let old_up = if touch { pointer(false) } else { key(false, false) };
            render(&mut bp, stale, if touch { vec![] } else { vec![key(true, true)] }, false);
            render(&mut bp, stale + tick, vec![old_up], true);
            render(&mut bp, stale + QUIET + tick, vec![], false);
            assert!(bp.settings.input_test.is_some());
            assert!(reader.lock().unwrap().gyro_exit_explicit_at.is_none());

            let action = stale + QUIET + tick * 2;
            if occluded {
                bp.launch_dialog = true;
                render(&mut bp, action, vec![key(true, false)], false);
                let current = reader.lock().unwrap();
                assert!(bp.settings.input_test.is_none());
                assert!(current.gyro_exit_explicit_at.is_none());
                assert!(current.gyro_exit_retired_generation.is_none());
                continue;
            }
            {
                let mut current = reader.lock().unwrap();
                let mut own_draw = current.clone();
                own_draw.wizard_visit = None;
                assert!(!current.request_gyro_exit_recovery(&own_draw, held, action));
            }
            if touch {
                render(&mut bp, action, vec![egui::Event::PointerMoved(point), pointer(true)], false);
                render(&mut bp, action + tick, vec![pointer(false)], false);
            } else {
                render(&mut bp, action, vec![key(true, false)], false);
                render(&mut bp, action + tick, vec![key(false, false)], false);
            }
            assert_eq!(reader.lock().unwrap().gyro_exit_explicit_at, Some(held));

            let mut clear = action + tick * 2;
            if resume {
                publish(&selected, &other, clear);
                render(&mut bp, clear, vec![], false);
                assert!(reader.lock().unwrap().gyro_exit_explicit_at.is_none());
                let second_stale = clear + details::MAX_SAMPLE_AGE;
                render(&mut bp, second_stale + QUIET, vec![], false);
                assert!(bp.settings.input_test.is_some());
                render(&mut bp, second_stale + QUIET + tick, vec![key(true, false)], false);
                render(&mut bp, second_stale + QUIET + tick * 2, vec![key(false, false)], false);
                clear = second_stale + QUIET + tick * 3;
            }
            // A late old controller action drains inside the overlay and must
            // restart quiet, never click the parent wizard.
            render(&mut bp, clear, vec![], true);
            render(&mut bp, clear + tick, vec![], false);
            render(&mut bp, clear + QUIET, vec![], false);
            assert!(bp.settings.input_test.is_some());
            render(&mut bp, clear + QUIET + tick, vec![], false);
            assert!(bp.settings.input_test.is_none() && !bp.focus.take_press());
            assert_eq!(TestRequest::current_wizard_visit(&bp, &ctx), Some(visit));
            let retired = reader.lock().unwrap();
            assert!(retired.retired && !retired.disconnected);
            assert!(retired.button_exit_source.as_ref().unwrap().release == BackRelease::Pending);
            assert_eq!(retired.gyro_exit_retired_generation, (!selected_source).then_some(22));
            assert!(!retired.motion_capture.started() && retired.gyro_scope.is_none());
        }
    }

    #[test]
    fn w52_imu_cancel_waits_for_live_back_release_or_confirmed_loss() {
        let now = Instant::now();
        let pad = detected("synthetic-imu-quiet", "Pad", "SDL3", 0);
        let mut test = example();
        test.pad = Device::from(&pad);
        test.leaving = true;
        test.shared = Arc::new(Mutex::new(View {
            host: Some(TestOrigin::WizardGyro), transport: Some(pad.connection),
            generation: Some(17), ..View::default()
        }));
        let publish = |test: &Test, buttons: u16, at: Instant| {
            let mut observed = pad.clone();
            observed.live.raw_buttons = buttons;
            test.shared.lock().unwrap().ingest_pads_with_generation(
                &test.pad, &[observed], false, at, |_| Some(17));
        };
        publish(&test, 0, now);
        let down = now + Duration::from_millis(1);
        publish(&test, 0x2000, down);
        publish(&test, 0x2000, down + HOLD / 2);
        publish(&test, 0x2000, down + HOLD);
        assert!(test.shared.lock().unwrap().exit);
        let release = now + HOLD + QUIET;
        assert!(!test.calibration_exit_barrier(|| release, true, false).0);
        publish(&test, 0, release);
        assert!(!test.calibration_exit_barrier(|| release, true, false).0);
        // A squeezed/released Back between frames starts another quiet period.
        publish(&test, 0x2000, release + Duration::from_millis(1));
        publish(&test, 0, release + Duration::from_millis(2));
        let end = release + QUIET;
        assert!(!test.calibration_exit_barrier(|| end, true, false).0);
        // No sensor input or device write: remove this exact fake endpoint.
        test.shared.lock().unwrap().ingest_pads_with_generation(&test.pad, &[], false, end, |_| None);
        let (ready, lost, _) = test.calibration_exit_barrier(|| end, true, false);
        assert!(!ready && lost);
        let (ready, lost, _) = test.calibration_exit_barrier(|| end + QUIET, true, false);
        assert!(ready && lost && test.shared.lock().unwrap().retired);
    }

    #[test]
    fn w52_imu_two_retries_never_publish_partial_bias() {
        let prior = GyroBias { offset_deg_s: [0.3, -0.2, 0.1], calibrated: true };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        for count in [1, 47, 119] {
            cal.start().unwrap();
            assert!(matches!(cal.state(), CalibrationState::Sampling { collected: 0, .. }));
            for _ in 0..count {
                assert!(finish_gyro_sample(&mut cal, Some([0.5, -0.2, 0.2]), false).is_none());
            }
            // Even the potential last sample loses to explicit cancellation.
            assert!(finish_gyro_sample(&mut cal, Some([0.5, -0.2, 0.2]), true).is_none());
            assert_eq!(cal.state(), CalibrationState::Cancelled);
            assert_eq!(cal.bias(), prior);
        }
    }

    #[test]
    fn w52_pinned_gyro_wizard_retires_even_recycled_identity_and_exits_on_disconnect() {
        use client::pads::{GyroReportSource,GyroReportStamp};
        let host=Some(TestOrigin::WizardGyro);
        assert!(wizard_generation_current(host,Some(7),Some(7)));
        assert!(!wizard_generation_current(host,Some(7),Some(8)));
        assert!(!wizard_generation_current(host,None,Some(8)));
        assert!(wizard_generation_current(None,None,Some(8)));
        assert!(wizard_disconnect_exit(false,host,true));
        assert!(!wizard_disconnect_exit(false,Some(TestOrigin::ExistingRoot),true));
        let now=Instant::now();
        let pad=odin_deck("sdl-synthetic#ip=odin-0");
        let chosen=Device::from(&pad);
        let report=GyroReportStamp{source:GyroReportSource::OdinEvdev,generation:7,timestamp_ns:1,received_at:now};
        let mut view=View{host,bound:Some(Arc::new(chosen.clone())),generation:Some(7),
            transport:Some(pad.connection),gyro_report:Some(report),..View::default()};
        let presented=view.clone();
        assert!(wizard_gyro_selection_current(&presented,&view));
        let mut changed=view.clone();
        changed.bound=Some(Arc::new(chosen.clone()));
        assert!(!wizard_gyro_selection_current(&presented,&changed));
        changed=view.clone();
        changed.gyro_report=Some(GyroReportStamp{generation:8,..report});
        assert!(!wizard_gyro_selection_current(&presented,&changed));
        assert!(view.motion_capture.start(Some(report),now));
        view.ingest_pads(&chosen,&[],false,now);
        assert!(view.disconnected && view.bound.is_none() && view.gyro_scope.is_none());
        assert_eq!(view.motion_capture.failure_at(now),Some(MotionFailure::Lost));
        assert!(view.motion_capture.take(now).is_none());
        assert!(!wizard_gyro_selection_current(&presented,&view));
    }


    #[test]
    fn m46a_details_test_twins_preserve_input_and_retire_recycled_return_focus() {
        use super::super::{
            ActiveSkin, apply_live_skin_with_path, controller::detail_test_fixture,
            controller_calibration_row_id,
        };
        for recycled in [false, true] {
            let now = Instant::now();
            let ctx = Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);

            let mut selected = detected("m46a-detail-a", "Same controller", "SDL3", 0);
            selected.slot = Some(0);
            let mut twin = selected.clone();
            twin.id = "m46a-detail-b".into();
            twin.slot = Some(1);
            let initial = DetectionSnapshot {
                controllers: vec![selected.clone(), twin.clone()], ..Default::default()
            };
            let (request, visit) = detail_test_fixture(&mut bp, &ctx, &initial, &selected, None);
            let input_row = request.row_id;
            let mut view = View {
                host: Some(request.origin), detail_visit: request.detail_visit,
                generation: request.generation, transport: Some(request.transport),
                selected_back_only: true, details: Some(details::Tracking::default()),
                ..View::default()
            };
            view.ingest_pads_with_generation(&request.pad, &initial.controllers, false, now, |_| None);
            selected.slot = Some(1);
            selected.live.raw_buttons = 0x1000;
            twin.slot = Some(0);
            twin.live.raw_buttons = 0x2000;
            let reordered = [twin, selected.clone()];
            let at = now + Duration::from_millis(16);
            view.ingest_pads_with_generation(&request.pad, &reordered, false, at, |_| None);
            assert_eq!(view.live.as_ref().unwrap().raw_buttons, 0x1000);
            assert_eq!(view.seen.0 & (0x1000 | 0x2000), 0x1000);
            assert!(!view.exit);

            if recycled {
                // No intervening missing row; the new generation is the only
                // warning that the descriptor can now address a new instance.
                let next = at + Duration::from_millis(16);
                view.ingest_pads_with_generation(&request.pad, &reordered, false, next, |id|
                    (id == selected.id).then_some(29));
                assert!(view.disconnected && view.live.is_none() && view.bound.is_none());
                assert_eq!(view.seen.0, 0);
                assert!(view.details.as_ref().unwrap().sample(next).is_none());
                view.ingest_pads_with_generation(&request.pad, &reordered, false, next, |_| None);
                assert!(view.live.is_none(), "no old visit survives an apparent return");
            }
            let mut test = Test {
                pad: request.pad, shared: Arc::new(Mutex::new(view)), _subscription: None,
                leaving: true, quiet_since: None, quiet_detail_epoch: None,
                quiet_detail_revision: None, calibration: PadCalibration::default(),
                gyro_calibrator: GyroCalibrator::new(false), gyro_scope: None, read_only: true,
            };
            let leave = at + Duration::from_millis(32);
            assert!(!test.calibration_exit_barrier(|| leave, true, false).0);
            let (ready, lost, _) = test.calibration_exit_barrier(|| leave + QUIET, true, false);
            assert!(ready);
            assert_eq!(lost, recycled);
            visit.restore_focus(&mut bp, &ctx, lost);
            assert_eq!(bp.focus.current, Some(if recycled {
                controller_calibration_row_id("ctrl-w13-device-back")
            } else { input_row }));
            assert_eq!(visit.matches_host(&bp, &ctx), !recycled);
        }
    }

    #[test]
    fn w52_button_test_stale_and_same_name_reconnect_need_fresh_selected_visit() {
        let now = Instant::now();
        let mut pad = detected("fixture-button-root", "Same caption", "SDL3", 0);
        let chosen = Device::from(&pad);
        let transport = pad.connection;
        let fresh_view = |generation| View { host: Some(TestOrigin::ExistingRoot),
            generation, transport: Some(transport), ..View::default() };
        let mut view = fresh_view(Some(7));
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, now, |_| Some(7));
        pad.live.raw_buttons = 0x1000;
        let pressed = now + Duration::from_millis(16);
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, pressed, |_| Some(7));
        assert_eq!(view.seen.0 & 0x1000, 0x1000);
        let expired = pressed + details::MAX_SAMPLE_AGE;
        assert!(view.button_input_remaining(expired).is_none());
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(7));
        assert!(view.button_input_remaining(expired).is_some());
        assert_eq!(view.seen.0, 0); // held during a gap is not a tested new edge
        pad.live.raw_buttons = 0;
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(7));
        pad.live.raw_buttons = 0x1000;
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(7));
        assert_eq!(view.seen.0 & 0x1000, 0x1000);
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(8));
        assert!(view.disconnected && view.bound.is_none() && view.live.is_none() && view.seen.0 == 0);
        view.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(8));
        assert!(view.disconnected && view.live.is_none());
        let mut explicit = fresh_view(Some(8));
        explicit.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| Some(8));
        assert!(explicit.live.is_some() && explicit.seen.0 == 0);
        let mut anonymous = fresh_view(None);
        anonymous.ingest_pads_with_generation(&chosen, &[pad.clone()], false, expired, |_| None);
        anonymous.ingest_pads_with_generation(&chosen, &[pad], false, expired, |_| Some(9));
        assert!(anonymous.disconnected && anonymous.live.is_none());
    }

    #[test]
    fn w52_button_test_physical_release_is_fresh_but_explicit_touch_can_leave() {
        let now = Instant::now();
        let pad = detected("fixture-button-exit", "Synthetic", "SDL3", 0);
        let chosen = Device::from(&pad);
        let view = View {
            host: Some(TestOrigin::ExistingRoot), generation: Some(7),
            bound: Some(Arc::new(chosen.clone())), live: Some(LiveInput::default()),
            button_input_observed_at: Some(now), exit: true,
            button_exit_source: Some(ButtonExitSource {
                address: Arc::new(ProbeAddress { pad: chosen.clone(), transport: pad.connection,
                    generation: Some(7) }),
                back: 0x2000, release: BackRelease::Observed(now), last_observed_at: now,
            }),
            ..View::default()
        };
        let mut test = Test {
            pad: chosen, shared: Arc::new(Mutex::new(view)), _subscription: None,
            leaving: true, quiet_since: None, quiet_detail_epoch: None, quiet_detail_revision: None,
            calibration: PadCalibration::default(), gyro_calibrator: GyroCalibrator::new(false),
            gyro_scope: None, read_only: false,
        };
        // The old neutral sample is expired; a physical Back exit is not a
        // verified release even when no input arrived at the launcher.
        let expired = now + details::MAX_SAMPLE_AGE;
        assert!(!test.button_exit_barrier(|| expired, true).0);
        assert!(!test.button_exit_barrier(|| expired + QUIET, true).0);
        // An explicit pointer/keyboard return still works without requiring
        // a dead controller to produce another sample.
        test.shared.lock().unwrap().button_exit_explicit = true;
        let at = expired + QUIET;
        assert!(!test.button_exit_barrier(|| at, true).0);
        assert!(!test.button_exit_barrier(|| at + QUIET - Duration::from_millis(1), true).0);
        assert!(test.button_exit_barrier(|| at + QUIET, true).0);
        assert!(test.shared.lock().unwrap().retired);
    }

    #[test]
    fn m55q_second_pad_back_waits_for_its_own_unique_current_release() {
        let now = Instant::now();
        let primary = detected("test-primary", "Twin", "SDL3", 0);
        let second = detected("test-secondary", "Twin", "SDL3", 0x2000);
        let first = Arc::new(Device::from(&primary));
        let mut test = Test {
            pad: (*first).clone(),
            shared: Arc::new(Mutex::new(View {
                host: Some(TestOrigin::ExistingRoot),
                generation: Some(42),
                bound: Some(first),
                live: Some(primary.live.clone()),
                button_input_observed_at: Some(now),
                exit: true,
                button_exit_source: Some(ButtonExitSource {
                    address: Arc::new(ProbeAddress {
                        pad: Device::from(&second),
                        transport: second.connection,
                        generation: Some(73),
                    }),
                    back: 0x2000,
                    release: BackRelease::Pending,
                    last_observed_at: now,
                }),
                ..View::default()
            })),
            _subscription: None,
            leaving: true,
            quiet_since: None,
            quiet_detail_epoch: None,
            quiet_detail_revision: None,
            calibration: PadCalibration::default(),
            gyro_calibrator: GyroCalibrator::new(false),
            gyro_scope: None,
            read_only: false,
        };
        let mut neutral = second.clone();
        neutral.live.raw_buttons = 0;
        let publish = |test: &Test, pads: &[DetectedController], generation, at| {
            let mut reader = test.shared.lock().unwrap();
            let changed = reader
                .button_exit_source
                .as_mut()
                .unwrap()
                .observe(pads, at, &|id| {
                    if id == "test-secondary" {
                        generation
                    } else {
                        Some(42)
                    }
                });
            if changed {
                reader.button_input_revision = reader.button_input_revision.wrapping_add(1);
            }
            reader.button_input_observed_at = Some(at);
        };
        let at = |ms| now + Duration::from_millis(ms);
        publish(&test, &[primary.clone(), second.clone()], Some(73), at(0));
        assert!(!test.button_exit_barrier(|| at(0), true).0);
        publish(
            &test,
            &[primary.clone(), neutral.clone(), second.clone()],
            Some(73),
            at(140),
        );
        assert!(
            !test
                .shared
                .lock()
                .unwrap()
                .button_exit_source
                .as_ref()
                .unwrap()
                .release
                .is_current(at(140))
        );
        assert!(
            !test.button_exit_barrier(|| at(140), true).0,
            "ambiguous routes"
        );
        publish(&test, &[primary.clone(), neutral.clone()], None, at(290));
        assert!(
            !test
                .shared
                .lock()
                .unwrap()
                .button_exit_source
                .as_ref()
                .unwrap()
                .release
                .is_current(at(290))
        );
        assert!(
            !test.button_exit_barrier(|| at(290), true).0,
            "missing generation"
        );
        publish(
            &test,
            &[primary.clone(), neutral.clone()],
            Some(73),
            at(310),
        );
        assert!(!test.button_exit_barrier(|| at(310), true).0);
        // A complete second press and release between paints must restart quiet,
        // even though the new visible report is again neutral.
        publish(&test, &[primary.clone(), second], Some(73), at(440));
        publish(&test, &[primary, neutral], Some(73), at(450));
        assert!(!test.button_exit_barrier(|| at(450), true).0);
        assert!(!test.button_exit_barrier(|| at(589), true).0);
        assert!(test.button_exit_barrier(|| at(590), true).0);
        assert!(test.shared.lock().unwrap().retired);
    }

    #[test]
    fn m55q_simultaneous_buttons_do_not_mask_current_axis_evidence() {
        let mut raw = detected("test-axis", "Twin", "SDL3", 0x1300).live;
        raw.paddles = [true, false, true, false];
        raw.pad_test.paired_click = true;
        raw.pad_test.axes = [
            Some(true),
            Some(true),
            None,
            Some(true),
            Some(true),
            Some(false),
        ];
        raw.raw_lx = 0.486;
        raw.raw_ly = -0.734;
        raw.lx = 0.321;
        raw.ly = -0.555;
        raw.raw_rx = 0.87; // stale numerical storage is not a witnessed axis
        raw.rx = 0.61;
        raw.raw_ry = f32::NAN;
        raw.ry = 0.81;
        raw.raw_lt = 0.49;
        raw.lt = 0.41;
        raw.raw_rt = 0.92;
        let frame = visible(&raw);
        assert_eq!(Buttons::from_live(&frame).0, 0x1300 | (1 << 18) | (1 << 20));
        assert_eq!(
            Buttons::observed(&frame).0,
            Buttons::from_live(&frame).0 | Buttons::TOUCH
        );
        assert_eq!(
            frame.pad_test.axes, [None; 6],
            "rounded frame is not calibration evidence"
        );
        assert_eq!(calibration_stick_axes(&frame), [None, None]);
        assert_eq!(
            calibration_stick_axes(&raw),
            [Some([0.49, -0.73, 0.32, -0.56]), None]
        );
        let [left, right] = details::Side::pair_from_live(&raw);
        assert_eq!(left.trigger, [Some(0.49), Some(0.41)]);
        assert_eq!(right.raw, [None, None]);
        assert_eq!(right.calibrated, [None, Some(0.81)]);
        assert_eq!(right.trigger, [None, None]);
    }

    #[test]
    fn m30n_pad_test_pairs_independent_touch_click() {
        use client::pads::{NativeTouchCapabilities, TouchpadFinger};
        let at = Instant::now();
        let pair = NativeTouchCapabilities { paired: true, click: [true, true, false],
            contact: [true, true, false], ..Default::default() };
        let mut pad = odin_deck("sdl-1#ip=odin-0");
        let selected = Device::from(&pad);
        for side in 0..2 {
            let mut view = View::default();
            let mut fingers = [TouchpadFinger::default(); 3];
            let publish = |v: &mut View, p: &mut DetectedController, caps, sample: &[TouchpadFinger; 3]| {
                p.live.pad_test.observe_pair(caps, sample);
                v.ingest_pads(&selected, std::slice::from_ref(p), false, at);
                Buttons::observed(v.live.as_ref().unwrap()).0 & Buttons::TOUCH
            };
            fingers[side].down = true;
            assert_eq!(publish(&mut view, &mut pad, pair, &fingers), 0); // contact only
            fingers[side].click = true;
            assert_eq!(publish(&mut view, &mut pad, NativeTouchCapabilities::default(), &fingers), 0);
            assert_eq!(publish(&mut view, &mut pad, NativeTouchCapabilities {
                paired: true, ..Default::default() }, &fingers), 0); // unproven button
            assert_eq!(view.seen.0 & Buttons::TOUCH, 0);
            assert_eq!(publish(&mut view, &mut pad, pair, &fingers), Buttons::TOUCH);
            assert_eq!(Buttons::from_live(&pad.live).0 & Buttons::TOUCH, 0); // no game/probe remap
            fingers[side].click = false;
            assert_eq!(publish(&mut view, &mut pad, pair, &fingers), 0);
            assert_eq!(view.seen.0 & Buttons::TOUCH, Buttons::TOUCH);
            let replacement = odin_deck("sdl-7#ip=odin-0");
            view.ingest_pads(&selected, std::slice::from_ref(&replacement), false, at);
            assert_eq!(view.bound.as_ref().unwrap().id, replacement.id);
            assert_eq!(view.seen.0 & Buttons::TOUCH, 0);
            assert_eq!(Buttons::observed(view.live.as_ref().unwrap()).0 & Buttons::TOUCH, 0);
        }
        // A normal single surface keeps the standard physical SDL touchpad button.
        pad.live.touchpad = true;
        assert_eq!(Buttons::observed(&pad.live).0 & Buttons::TOUCH, Buttons::TOUCH);
    }

    #[test]
    fn same_owned_interface_rebinds_and_starts_a_clean_observation_epoch() {
        let now = Instant::now();
        let a = odin_deck("sdl-1#ip=odin-0");
        let chosen = Device::from(&a);
        let mut view = View::default();
        view.ingest_pads(&chosen, std::slice::from_ref(&a), false, now);
        let mut pressed = a.clone();
        pressed.live.paddles = [true; 4];
        view.ingest_pads(&chosen, &[pressed], false, now);
        assert_ne!(view.seen.0, 0);
        view.pulse_requested = true;
        let baseline = client::pads::GyroReportStamp {
            source: client::pads::GyroReportSource::OdinEvdev,
            generation: 1, timestamp_ns: 1, received_at: now,
        };
        assert!(view.motion_capture.start(Some(baseline), now));
        let mut b = odin_deck("sdl-4#ip=odin-0");
        b.live.paddles[1] = true;
        view.ingest_pads(&chosen, std::slice::from_ref(&b), false, now);
        assert!(!view.disconnected && !view.pulse_requested);
        assert_eq!(view.bound.as_ref().unwrap().id, b.id);
        assert_eq!(view.rebound_focus, Some(TestRequest::for_pad(&b, TestOrigin::ExistingRoot, None).row_id));
        assert_eq!(view.live.as_ref().unwrap().paddles, [false, true, false, false]);
        assert_eq!(view.seen.0, 0); // held on rebind is not a fresh press
        assert_eq!(view.motion_capture.take(now), None);
        b.live.paddles = [false; 4];
        view.ingest_pads(&chosen, &[b], false, now);
        assert_eq!(view.live.as_ref().unwrap().paddles, [false; 4]);
    }

    #[test]
    fn target_transport_or_ambiguous_replacement_clears_and_requires_reselection() {
        let now = Instant::now();
        let a = odin_deck("sdl-1#ip=odin-0");
        let chosen = Device::from(&a);
        let mut ds5 = odin_deck("sdl-4#ip=odin-0");
        ds5.vendor_id = 0x054c;
        ds5.product_id = 0x0ce6;
        let mut wireless = a.clone();
        wireless.connection = ConnectionKind::Wireless;
        for replacement in [vec![ds5], vec![wireless], vec![odin_deck("unrelated-usb")],
            vec![odin_deck("sdl-4#ip=odin-0"), odin_deck("sdl-9#ip=odin-0")], vec![a.clone(), a.clone()]]
        {
            let mut view = View::default();
            view.ingest_pads(&chosen, std::slice::from_ref(&a), false, now);
            view.pulse_requested = true;
            view.ingest_pads(&chosen, &replacement, false, now);
            assert!(view.disconnected && view.live.is_none() && view.bound.is_none());
            assert!(!view.has_rumble && !view.pulse_requested && view.seen.0 == 0);
            view.ingest_pads(&chosen, std::slice::from_ref(&a), false, now);
            assert!(view.disconnected && view.live.is_none());
        }
    }

    #[test]
    fn observed_owned_xb360_reports_target_limit_even_without_a_bus_reply() {
        let mut xb = odin_deck("sdl-7#ip=odin-0");
        xb.vendor_id = 0x045e;
        xb.product_id = 0x028e;
        xb.has_gyro = false;
        let device = Device::from(&xb);
        let mut view = View::default();
        view.ingest_pads(&device, &[xb], false, Instant::now());
        assert_eq!(view.motion_reason, MotionReason::VirtualXbox360 { target_profile: "xb360".into() });
    }

    #[test]
    fn live_p1_to_p4_are_independent_of_latched_history() {
        for mask in 0u32..16 {
            let mut sample = odin_deck("sdl-1#ip=odin-0");
            let chosen = Device::from(&sample);
            let mut v = View::default();
            let now = Instant::now();
            v.ingest_pads(&chosen, std::slice::from_ref(&sample), false, now);
            sample.live.paddles = std::array::from_fn(|i| mask & (1 << i) != 0);
            v.ingest_pads(&chosen, std::slice::from_ref(&sample), false, now);
            assert_eq!(Buttons::from_live(v.live.as_ref().unwrap()).0 >> 18, mask);
            sample.live.paddles = [false; 4];
            v.ingest_pads(&chosen, &[sample], false, now);
            assert_eq!(Buttons::from_live(v.live.as_ref().unwrap()).0 >> 18, 0);
            assert_eq!(v.seen.0 >> 18, mask);
        }
    }

    #[test]
    fn fake_pulse_dispatch_requires_fresh_unique_endpoint_and_never_claims_motor_movement() {
        use client::pads::haptics::PulseFeedback::*;
        let a = odin_deck("sdl-1#ip=odin-0");
        let address = ProbeAddress::from(&a);
        let mut missing = a.clone(); missing.has_rumble = false;
        let mut wireless = a.clone(); wireless.connection = ConnectionKind::Wireless;
        let mut changed = a.clone(); changed.product_id = 1;
        for (items, enabled, expected) in [(vec![a.clone()], true, true), (vec![a.clone()], false, false),
            (vec![], true, false), (vec![missing], true, false), (vec![a.clone(), a.clone()], true, false),
            (vec![wireless], true, false), (vec![changed], true, false)] {
            let mut calls = 0;
            assert_eq!(address.dispatch(&items, enabled, |p| {
                assert_eq!(p.id, a.id);
                calls += 1;
                Some(())
            }).is_some(), expected);
            assert_eq!(calls, expected as usize);
        }
        for result in [None, Some(Requested), Some(DriverAccepted), Some(NotDelivered)] {
            assert_eq!(ProbeReceipt::observed(false, true, result), ProbeReceipt::NoEndpoint);
            assert_eq!(ProbeReceipt::observed(true, false, result), ProbeReceipt::Disabled);
            assert_eq!(ProbeReceipt::observed(true, true, result),
                result.map(ProbeReceipt::Feedback).unwrap_or(ProbeReceipt::Unverified));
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
        assert!(view.armed[0].pad.backend == "SDL3");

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
        let expected = controller_test_row_key(&snapshot.controllers[4]);
        assert_eq!(keys, [expected.as_str()]);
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
        assert_eq!(view.armed[0].pad.id, "pad-2");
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
        assert_eq!(view.armed[0].pad.id, "pad-2");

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
    fn w50_gyro_mode_row_does_not_treat_calibration_as_runtime_output() {
        let cfg = GyroConfig { behavior: GyroBehavior::AsMouse, ..Default::default() };
        let calibrated = GyroBias { calibrated:true, offset_deg_s:[0.1,-0.2,0.3] };
        let row = gyro_calibration_row(cfg,GyroCalibrationGate::Ready,Some(calibrated),false,None);
        let Row::Choice { value,note,step,.. } = row else { panic!("gyro choice") };
        assert_eq!(value,t!("As Mouse"));
        assert!(note.contains(t!("Gyro mapping saved; runtime output is not verified here.")));
        assert!(note.contains(t!("Mouse mode requires an authorized native foreground game and relative pointer output.")));
        assert!(note.contains(t!("Mouse output is not available through the virtual gamepad.")));
        assert!(note.contains("+0.10"));
        assert!(step.menu.as_ref().unwrap().entries.iter().any(|(_,label)|label==t!("Off")));
        let failed=gyro_mapping_note(cfg.behavior,GyroCalibrationGate::Ready,Some(calibrated),true);
        assert!(failed.contains(t!("Gyro mapping could not be saved.")));
        assert!(!failed.contains(t!("Gyro mapping saved; runtime output is not verified here.")));
        assert!(failed.contains(t!("Mouse output is not available through the virtual gamepad.")));
        assert!(failed.contains("+0.10"));
    }

    #[test]
    fn w50_gyro_native_relative_config_does_not_relabel_virtual_target_or_grant_runtime() {
        use GyroBehavior::*;
        let gate=GyroCalibrationGate::NoTargetMotion {target:EmulatedDevice::Xbox360};
        assert_eq!(gyro_behavior_options(Off,gate,false),[Off]);
        assert_eq!(gyro_behavior_options(AsMouse,gate,false),[Off,AsMouse]);
        assert_eq!(gyro_behavior_options(Off,gate,true),[Off,AsMouse]);
        assert!(!gyro_behavior_selectable(AsMouse,gate,false));
        assert!(gyro_behavior_selectable(AsMouse,gate,true));
        assert!(!gyro_behavior_selectable(AsRightStick,gate,true));
        assert!(gyro_behavior_selectable(Off,gate,false));
        let cfg=GyroConfig{behavior:AsMouse,..Default::default()};
        let row=gyro_calibration_row(cfg,gate,None,false,None);
        let Row::Choice{value,note,step,..}=row else {panic!("saved mapping row")};
        assert_eq!(value,t!("As Mouse"));
        assert!(note.contains("xb360"));
        assert!(note.contains(t!("Mouse output is not available through the virtual gamepad.")));
        assert!(note.contains(t!("Gyro mapping saved; runtime output is not verified here.")));
        assert_eq!(step.menu.as_ref().unwrap().entries.len(),2);
        assert_eq!(gyro_behavior_options(AsMouse,GyroCalibrationGate::NoHardwareImu,false),[Off,AsMouse]);
    }

    #[test]
    fn w30_gyro_activation_options_fail_closed_and_keep_saved_value() {
        use GyroActivation::*;
        use GyroActivationCapability::*;
        let caps=GyroActivationCapabilities{trackpad_touch:Missing,back_paddle:Unknown};
        let options=gyro_activation_modes(AlwaysOn,caps);
        assert_eq!(options,[AlwaysOn,LeftTriggerPull,RightTriggerPull,ButtonHold,ButtonNotHeld]);
        assert_eq!(gyro_activation_pick(RightTriggerPull,&options,ChoiceChange::Step(1)),Some(ButtonHold));
        assert_eq!(gyro_activation_pick(AlwaysOn,&options,ChoiceChange::Pick(options.len())),None);
        let retained=GyroConfig{activation:StickTouch,..GyroConfig::default()};
        let options=gyro_activation_modes(retained.activation,caps);
        assert_eq!(options,[AlwaysOn,LeftTriggerPull,RightTriggerPull,StickTouch,ButtonHold,ButtonNotHeld]);
        assert_eq!(gyro_activation_pick(StickTouch,&options,ChoiceChange::Pick(3)),None);
        assert_eq!(gyro_activation_pick(StickTouch,&options,ChoiceChange::Step(1)),Some(ButtonHold));
        let rows=gyro_mapping_rows_for_capabilities(retained,false,caps,None);
        let Row::Choice{value,note,step,..}=&rows[0] else{panic!("activation choice")};
        assert_eq!(value,t!("Trackpad Touch"));
        assert!(note.contains(t!("Not supported on this device")));
        assert!(note.contains(t!("Unknown")));
        let menu=step.menu.as_ref().unwrap();
        assert_eq!(menu.selected,Some(3));
        assert!(!menu.entries.iter().any(|(_,label)|label==t!("Back Grip Paddle")));
        let available=GyroActivationCapabilities{trackpad_touch:Supported,back_paddle:Supported};
        let all=gyro_activation_modes(AlwaysOn,available);
        assert_eq!(all,GYRO_ACTIVATIONS);
        let rows=gyro_mapping_rows_for_capabilities(retained,false,available,None);
        let Row::Choice{note,..}=&rows[0] else{panic!("activation choice")};
        assert!(note.is_empty());
    }

    #[test]
    fn w23_button_hold_uses_real_physical_menu_and_explicit_unbound() {
        let config = GyroConfig::default();
        let rows = gyro_mapping_rows_for(config, false);
        assert_eq!(rows.len(), 3);
        let Row::Choice { step, .. } = &rows[0] else { panic!("activation choice") };
        let menu = step.menu.as_ref().unwrap();
        assert!(menu.entries.iter().any(|(_, label)| label == t!("Button Hold")));
        let options = gyro_activation_button_choices();
        assert_eq!(options.len(), activation_buttons().len() + 1);
        assert_eq!(options[0], (0, t!("Unbound")));
        for ((mask, _), (_, physical_mask)) in options[1..].iter().zip(activation_buttons()) {
            assert_eq!(mask, physical_mask);
            assert!(mask.is_power_of_two());
        }
        let mut masks = std::collections::BTreeSet::new();
        assert!(options.iter().all(|(mask, _)| masks.insert(*mask)));
        let on = GyroConfig { activation: GyroActivation::ButtonHold, activation_button_mask: 0, ..config };
        let rows = gyro_mapping_rows_for(on, false);
        assert_eq!(rows.len(), 4);
        let Row::Choice { key, value, note, step, at_start, .. } = &rows[1] else { panic!("button choice") };
        assert_eq!(key, "ctrl-gyro-activation-button");
        assert_eq!(value, t!("Unbound"));
        assert_eq!(note, t!("No activation button is assigned."));
        assert!(*at_start);
        let menu = step.menu.as_ref().unwrap();
        assert_eq!(menu.selected, Some(0));
        assert_eq!(menu.entries, options.iter().map(|(mask, label)|
            (format!("{mask:04x}"), (*label).to_owned())).collect::<Vec<_>>());
    }

    #[test]
    fn w23_button_hold_changes_only_a_valid_current_mode_and_reads_back_failures() {
        let options = gyro_activation_button_choices();
        let first = options[1].0;
        let second = options[2].0;
        let mut cfg = GyroConfig { activation: GyroActivation::ButtonHold, activation_button_mask: first, ..GyroConfig::default() };
        assert_eq!(next_gyro_activation_button(cfg, ChoiceChange::Pick(2)), Some(second));
        assert_eq!(next_gyro_activation_button(cfg, ChoiceChange::Pick(0)), Some(0));
        assert_eq!(next_gyro_activation_button(cfg, ChoiceChange::Step(-1)), Some(0));
        assert_eq!(next_gyro_activation_button(cfg, ChoiceChange::Pick(options.len())), None);
        cfg.activation = GyroActivation::AlwaysOn;
        assert_eq!(next_gyro_activation_button(cfg, ChoiceChange::Pick(2)), None);
        cfg.activation = GyroActivation::ButtonHold;
        // A failed attempt to pick the second entry cannot replace the
        // actual first-entry readback supplied by gyro_config().
        let rows = gyro_mapping_rows_for(cfg, true);
        let Row::Choice { note, .. } = &rows[0] else { panic!("activation choice") };
        assert_eq!(note, t!("Gyro mapping could not be saved."));
        let Row::Choice { value, note, step, .. } = &rows[1] else { panic!("button choice") };
        assert_eq!(value, options[1].1);
        assert_eq!(note, t!("Gyro mapping could not be saved."));
        assert_eq!(step.menu.as_ref().unwrap().selected, Some(1));
        let reverse=GyroConfig{activation:GyroActivation::ButtonNotHeld,..cfg};
        let rows=gyro_mapping_rows_for(reverse,false);
        let Row::Choice{value,..}=&rows[0] else{panic!("reverse activation choice")};
        assert_eq!(value,t!("Released"));
        let Row::Choice{value,..}=&rows[1] else{panic!("reverse button choice")};
        assert_eq!(value,options[1].1);
        assert_eq!(next_gyro_activation_button(reverse,ChoiceChange::Pick(2)),Some(second));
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
    fn ui_w19_imu_only_120_independent_reports_offer_a_bias_at_any_poll_rate() {
        use client::pads::{GyroReportSource, GyroReportStamp};
        use super::super::controller_wizard::MotionCapture;
        let start = Instant::now();
        let rate = [0.25, -0.25, 0.5];
        for step in [8, 16, 33].map(Duration::from_millis) {
            let mut capture = MotionCapture::default();
            let mut cal = GyroCalibrator::new(true);
            let stamp = |ns, at| GyroReportStamp {
                source: GyroReportSource::OdinEvdev,
                generation: 3, timestamp_ns: ns, received_at: at,
            };
            let mut previous = stamp(1, start);
            assert!(capture.start(Some(previous), start));
            assert!(cal.start().is_ok());
            for n in 1..=120 {
                let now = start + step * n;
                let report = stamp(u64::from(n) + 1, now);
                for _ in 0..5 { capture.publish(Some(report), rate, now); }
                capture.publish(Some(previous), rate, now);
                let candidate = finish_gyro_sample(&mut cal, capture.take(now), false);
                if n == 120 {
                    assert_eq!(candidate.unwrap().offset_deg_s, rate);
                } else {
                    assert!(candidate.is_none());
                    assert!(matches!(cal.state(), CalibrationState::Sampling { collected, .. } if collected == n as usize));
                }
                capture.publish(Some(report), rate, now);
                assert!(finish_gyro_sample(&mut cal, capture.take(now), false).is_none());
                previous = report;
            }
        }
    }

    #[test]
    fn w09_k6_gyro_calibration_transitions_to_a_scoped_candidate() {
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
            if let Some(bias) = finish_gyro_sample(&mut cal, Some(sample), false) {
                final_bias = Some(bias);
            }
        }
        assert_eq!(cal.state(), CalibrationState::Completed);
        let bias = final_bias.expect("calibration should complete");
        assert!(bias.calibrated);
        assert!((bias.offset_deg_s[0] - 0.3).abs() < 0.01);
        assert!((bias.offset_deg_s[1] + 0.3).abs() < 0.01);
        assert!((bias.offset_deg_s[2] - 0.2).abs() < 0.01);

    }

    #[test]
    fn w09_k6_gyro_back_wins_over_final_sample_and_preserves_prior() {
        let prior = GyroBias { offset_deg_s: [0.1, 0.2, 0.3], calibrated: true };
        let mut cal = GyroCalibrator::with_params(true, 2, 15.0);
        cal.start().unwrap();
        assert!(finish_gyro_sample(&mut cal, Some([0.4, 0.5, 0.6]), false).is_none());
        assert!(finish_gyro_sample(&mut cal, Some([0.4, 0.5, 0.6]), true).is_none());
        assert_eq!(cal.state(), CalibrationState::Cancelled);
        assert_eq!(cal.bias(), GyroBias::default());

        let mut prior_cal = GyroCalibrator::with_prior_bias(true, prior);
        prior_cal.start().unwrap();
        assert!(finish_gyro_sample(&mut prior_cal, Some([0.4, 0.5, 0.6]), true).is_none());
        assert_eq!(prior_cal.bias(), prior);
    }
}
