//! The controller tester consumes only launcher navigation. It never grabs a
//! controller, restarts SDL or modifies input settings. Device identity lives
//! for this single inspection, not in saved preferences.
mod display;
#[cfg(test)]
mod tests;

use super::{BigPicture, CONTROLLER, Page, Row, act};
use crate::bigpicture::{Playback, input::Press};
use client::{DetectedController, DetectionSnapshot, LiveInput, PadCalibration};
use egui::{Context, Id, Ui};
use i18n::t;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ui::{Theme, icons};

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
    /// The slot may change when a different controller disconnects.
    fn matches(&self, pad: &DetectedController) -> bool {
        self.id == pad.id
            && self.backend == pad.backend
            && self.name == pad.name
            && self.vendor == pad.vendor_id
            && self.product == pad.product_id
    }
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
        (v.clamp(min, max) * scale).round() / scale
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
    v
}

#[derive(Clone, Default, PartialEq)]
struct View {
    live: Option<LiveInput>,
    seen: Buttons,
    disconnected: bool,
    armed: Vec<Arc<Device>>,
    held: Option<(String, Instant)>,
    exit: bool,
    opening: Option<Buttons>,
    stale: bool,
}

impl View {
    fn ingest(&mut self, chosen: &Device, all: &DetectionSnapshot, swap: bool, now: Instant) -> bool {
        let previous = self.clone();
        let back = if swap { 0x1000 } else { 0x2000 };
        let mut matching = all.controllers.iter().filter(|p| chosen.matches(p));
        if !self.disconnected
            && let Some(pad) = matching.next()
            && matching.next().is_none()
        {
            let pressed = Buttons::from_live(&pad.live);
            // A held confirm or stuck button on entry must not mark that
            // control as tested or prevent checking other buttons.
            let pending = self.opening.get_or_insert(pressed);
            pending.0 &= pressed.0;
            self.seen.0 |= pressed.0 & !pending.0;
            self.live = Some(visible(&pad.live));
        } else if !self.stale && self.live.is_none() && !self.disconnected {
            // An inspection can start halfway through a host enumeration.
            // One empty publication at that boundary is inconclusive.
            self.stale = true;
        } else {
            // Reconnection requires a new explicit selection, even if a
            // recycled slot, device path or SDL instance ID looks familiar.
            self.disconnected = true;
            self.live = None;
            self.seen = Buttons::default();
        }
        // Only a release on this connection authorizes its next Back hold.
        // Forget missing, ambiguous and chorded sources independently.
        let pads = &all.controllers;
        let unique = |p: &DetectedController| pads.iter().filter(|other| other.id == p.id).count() == 1;
        self.armed.retain(|device| {
            pads.iter().any(|p| {
                device.matches(p) && unique(p) && p.live.raw_buttons & (back | 0x0400) != (back | 0x0400)
            })
        });
        if self.live.is_some() || self.disconnected {
            for p in pads {
                if p.live.raw_buttons & back == 0 && unique(p) && !self.armed.iter().any(|d| d.matches(p)) {
                    self.armed.push(Arc::new(Device::from(p)));
                }
            }
        }
        let old = self.held.as_ref().map(|h| h.0.as_str());
        let down = all
            .controllers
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
}

impl Test {
    fn begin(pad: Device, ctx: &Context, swap: bool) -> Self {
        let shared = Arc::new(Mutex::new(View::default()));
        let data = shared.clone();
        let watch = pad.clone();
        let wake = ctx.clone();
        let guard = DetectionSnapshot::inspect_inputs(move |next| {
            let changed = data
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ingest(&watch, next, swap, Instant::now());
            if changed {
                wake.request_repaint_after_for(Duration::from_millis(16), egui::ViewportId::ROOT);
            }
        });
        Self {
            pad,
            shared,
            _subscription: Some(Box::new(guard)),
            leaving: false,
            quiet_since: None,
            calibration: client::controller_settings().calibration.clamped(),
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

pub(super) fn rows(bp: &BigPicture, devices: &DetectionSnapshot) -> Vec<Row> {
    if bp.in_game() || bp.playback != Playback::Idle {
        return vec![Row::Info {
            label: t!("Test Device Inputs").into(),
            value: t!("Available when no game is running").into(),
        }];
    }
    devices
        .controllers
        .iter()
        .enumerate()
        .map(|(index, item)| {
            if item.backend == "sysfs" {
                return Row::Info {
                    label: item.name.clone(),
                    value: t!("No permissions").into(),
                };
            }
            let pad = Device::from(item);
            Row::Button {
                key: format!("ctrl-test-{}", pad.id),
                icon: icons::CONTROLLER,
                label: t!(
                    "Test input · {number} · {controller}",
                    number = index + 1,
                    controller = &pad.name
                ),
                checked: false,
                danger: false,
                act: act(move |bp, f, ctx| {
                    if bp.playback == Playback::Idle && !bp.in_game() {
                        bp.settings.input_test = Some(Test::begin(pad, ctx, f.app.prefs.bigpicture_swap_ab));
                        ctx.request_repaint();
                    }
                }),
            }
        })
        .collect()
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
        bp.settings.stop_input_test();
        return true;
    }

    let test = bp.settings.input_test.as_mut().unwrap();
    let view = test.shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let now = Instant::now();
    let back_key = presses.iter().any(|(p, key)| *p == Press::B && *key);
    test.leaving |= view.exit || back_key;
    // Only the reader can confirm that Back stayed down. A repaint
    // after a stalled or disconnected sample is not a fresh observation.
    let clicked = display::draw(ui, theme, s, &test.pad, &view, test.calibration, test.leaving, swap);
    test.leaving |= clicked;
    // Drain the launcher queue and key/pointer releases. The host reader
    // suppresses held controls individually until neutral, so a drifting
    // stick or a broken trigger cannot trap the user in the tester.
    let clear = presses.is_empty() && ui.input(|i| i.keys_down.is_empty() && !i.pointer.any_down());
    if test.quiet(now, clear) {
        if view.disconnected {
            let id = Id::unique(("bp-set-row", CONTROLLER, "ctrl-refresh".to_string()));
            bp.focus.current = Some(id);
            bp.settings.last_focus = Some(id);
            bp.scroller("rows").target = 0.0;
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
        } else if !presses.is_empty() || back_key {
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
    }
}
