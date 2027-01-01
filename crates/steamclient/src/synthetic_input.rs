//! Translate legacy controller bindings into keyboard and mouse input for the
//! foreground game. Keep track of injected presses so they can be released.
use crate::{legacy::Sample, overlay, pads};
use std::{collections::BTreeSet, mem::size_of, thread, time::Duration};
use vdf::controller::{Control, LegacyMap, Output};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC_EX, MOUSE_EVENT_FLAGS,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
        MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
    },
    WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(test, derive(Debug))]
enum Button {
    Key(u16),
    Mouse(u8),
}

#[derive(Default)]
struct Frame {
    buttons: BTreeSet<Button>,
    wheel: BTreeSet<(Control, i8)>,
    motion: [f32; 2],
}

impl Frame {
    fn from_sample(sample: Sample, layout: &LegacyMap) -> Self {
        let mut frame = Self::default();
        for (&control, outputs) in &layout.0 {
            let pressed = sample.pressed(control);
            for output in outputs {
                match *output {
                    Output::Key(key) if pressed => {
                        frame.buttons.insert(Button::Key(key));
                    }
                    Output::MouseButton(button) if pressed => {
                        frame.buttons.insert(Button::Mouse(button));
                    }
                    Output::Wheel(direction) if pressed => {
                        frame.wheel.insert((control, direction));
                    }
                    Output::MouseMove if control.vector() => {
                        let [x, y] = sample.value(control);
                        let deadzone = if control == Control::Gyro { 0.02 } else { 0.15 };
                        if x.abs().max(y.abs()) > deadzone {
                            frame.motion[0] += x;
                            frame.motion[1] -= y;
                        }
                    }
                    _ => {}
                }
            }
        }
        frame
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: u32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

impl Button {
    fn event(self, down: bool) -> Option<INPUT> {
        match self {
            Button::Key(key) => {
                let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC_EX) };
                let mut flags = KEYBD_EVENT_FLAGS::default();
                if scan >> 8 == 0xe0 {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                Some(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(key),
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                })
            }
            Button::Mouse(button) => {
                let (press, release, data) = match button {
                    1 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                    2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                    3 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                    4 | 5 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(button - 3)),
                    _ => return None,
                };
                Some(mouse(if down { press } else { release }, data, 0, 0))
            }
        }
    }
}

fn send(event: INPUT) -> bool {
    unsafe { SendInput(&[event], size_of::<INPUT>() as i32) == 1 }
}

fn foreground_game_window() -> Option<usize> {
    let window = unsafe { GetForegroundWindow() };
    let mut foreground_pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut foreground_pid)) };
    (foreground_pid == std::process::id()).then_some(window.0 as usize)
}

pub(crate) fn focused_window() -> Option<usize> {
    (!overlay::is_open()).then(foreground_game_window).flatten()
}

#[derive(Default)]
struct KeyLedger {
    held: BTreeSet<Button>,
    release_due: BTreeSet<Button>,
}

impl KeyLedger {
    fn project(&mut self, wanted: &BTreeSet<Button>, mut deliver: impl FnMut(Button, bool) -> bool) -> bool {
        self.release_due.extend(self.held.difference(wanted).copied());
        let held = &mut self.held;
        self.release_due.retain(|&button| {
            if deliver(button, false) {
                held.remove(&button);
                false
            } else {
                true
            }
        });
        // A failed or deferred release cannot be silently converted into a
        // new press, including when the new route maps to the same key.
        if !self.release_due.is_empty() { return false; }
        for &button in wanted {
            if !held.contains(&button) && deliver(button, true) {
                held.insert(button);
            }
        }
        true
    }
}

// Pure projection from one sampled route. Keep this boundary shared by the
// worker and the offline release-order tests; no device or OS events here.
fn scoped_frame(
    scope: &mut Option<pads::LegacyScope>,
    gate: &mut pads::LegacyHoldGate,
    current: Option<(pads::LegacyScope, &LegacyMap, Sample)>,
) -> (bool, Frame) {
    let next = current.as_ref().map(|(route, _, _)| *route);
    let changed = *scope != next;
    *scope = next;
    let frame = match current {
        Some((route, map, sample)) => Frame::from_sample(gate.filter(Some(route), map, sample), map),
        None => {
            gate.revoke();
            Frame::default()
        }
    };
    (changed, frame)
}

fn run() {
    let mut keys = KeyLedger::default();
    let mut gate = pads::LegacyHoldGate::default();
    let mut scope = None;
    let mut wheel = BTreeSet::new();
    let mut motion_remainder = [0.0; 2];
    loop {
        let current = focused_window().and_then(|window|
            pads::synthetic_sample().map(|(seat, generation, map, sample)|
                ((seat, generation, window), map, sample)));
        let (scope_changed, frame) = scoped_frame(
            &mut scope,
            &mut gate,
            current.as_ref().map(|(route, map, sample)| (*route, map.as_ref(), *sample)),
        );
        if scope_changed {
            wheel.clear();
            motion_remainder = [0.0; 2];
        }
        let send_current = |event| scope.is_some_and(|(seat, generation, window)|
            pads::send_if_legacy_current(seat, generation, || focused_window() == Some(window) && send(event)));
        let settled = keys.project(&frame.buttons, |button, down| {
            let Some(event) = button.event(down) else { return false };
            if down {
                send_current(event)
            } else {
                // SendInput targets the foreground application. On focus
                // loss, retain release debt rather than sending old input to
                // another process. Clean it before the next press in this game.
                foreground_game_window().is_some() && send(event)
            }
        });
        if settled {
            for (_, direction) in frame.wheel.difference(&wheel) {
                send_current(mouse(MOUSEEVENTF_WHEEL, (i32::from(*direction) * 120) as u32, 0, 0));
            }
            let [dx, dy] = std::array::from_fn(|axis| {
                let pixels = frame.motion[axis].clamp(-1.0, 1.0) * 12.0 + motion_remainder[axis];
                motion_remainder[axis] = pixels.fract();
                pixels as i32
            });
            if dx != 0 || dy != 0 {
                send_current(mouse(MOUSEEVENTF_MOVE, 0, dx, dy));
            }
        } else {
            motion_remainder = [0.0; 2];
        }
        wheel = frame.wheel;
        thread::sleep(Duration::from_millis(if scope.is_some() { 8 } else { 50 }));
    }
}

pub(crate) fn start() {
    if let Err(error) = thread::Builder::new()
        .name("controller-kbm".into())
        .spawn(run)
    {
        crate::log!("input: could not start controller keyboard and mouse worker: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pads::Pad;

    #[test]
    fn w52_focus_loss_defers_releases_and_flushes_them_before_any_new_press() {
        let a = Button::Key(b'A'.into());
        let b = Button::Key(b'B'.into());
        let mut ledger = KeyLedger::default();
        let mut events = Vec::new();
        let mut own_window = true;
        let mut step = |ledger: &mut KeyLedger, wanted: BTreeSet<Button>, focus: bool| ledger.project(&wanted, |key, down| {
            if !focus { return false; }
            events.push((key, down));
            true
        });
        assert!(step(&mut ledger, BTreeSet::from([a]), own_window));
        own_window = false;
        assert!(!step(&mut ledger, BTreeSet::new(), own_window));
        assert!(!step(&mut ledger, BTreeSet::from([b]), own_window));
        own_window = true;
        assert!(step(&mut ledger, BTreeSet::from([b]), own_window));
        assert!(step(&mut ledger, BTreeSet::from([b]), own_window));
        assert!(step(&mut ledger, BTreeSet::new(), own_window));
        assert!(events == [(a, true), (a, false), (b, true), (b, false)]);
    }

    #[test]
    fn keeps_shared_outputs_held_until_the_last_source_is_released() {
        let layout = LegacyMap(
            [
                (Control::A, vec![Output::Key(b'W'.into())]),
                (
                    Control::B,
                    vec![Output::Key(b'W'.into()), Output::Wheel(-1)],
                ),
                (Control::RightStick, vec![Output::MouseMove]),
            ]
            .into_iter()
            .collect(),
        );
        let frame = |buttons| {
            Frame::from_sample(
                Sample {
                    pad: Pad {
                        buttons,
                        ry: i16::MAX,
                        ..Pad::default()
                    },
                    ..Sample::default()
                },
                &layout,
            )
        };
        let both = frame(Control::A.button() | Control::B.button());
        let only_b = frame(Control::B.button());
        assert!(both.buttons == BTreeSet::from([Button::Key(b'W'.into())]));
        assert!(both.buttons == only_b.buttons);
        assert_eq!(only_b.wheel, BTreeSet::from([(Control::B, -1)]));
        assert_eq!(both.motion, [0.0, -1.0]);
        assert!(frame(0).buttons.is_empty());
    }

    fn trigger_buttons() -> LegacyMap {
        LegacyMap(
            [
                (Control::LT, vec![Output::MouseButton(1)]),
                (Control::RT, vec![Output::MouseButton(1)]),
                (Control::A, vec![Output::Key(b'F'.into())]),
            ]
            .into_iter()
            .collect(),
        )
    }

    fn triggers(lt: u8, rt: u8, a: bool) -> Sample {
        Sample {
            pad: Pad {
                lt,
                rt,
                buttons: if a { Control::A.button() } else { 0 },
                ..Pad::default()
            },
            ..Sample::default()
        }
    }

    // This recorder deliberately cannot construct INPUT or call any OS APIs.
    #[derive(Default)]
    struct Replay {
        scope: Option<pads::LegacyScope>,
        gate: pads::LegacyHoldGate,
        ledger: KeyLedger,
        received: Vec<(Button, bool)>,
        delivered: BTreeSet<Button>,
        release_blocked: bool,
    }

    impl Replay {
        fn step(
            &mut self,
            current: Option<(pads::LegacyScope, &LegacyMap, Sample)>,
            delivery: bool,
        ) -> (bool, bool) {
            let (changed, frame) = scoped_frame(&mut self.scope, &mut self.gate, current);
            let settled = self.ledger.project(&frame.buttons, |button, down| {
                if !delivery || (!down && self.release_blocked) {
                    return false;
                }
                if down {
                    assert!(self.delivered.insert(button), "duplicate press");
                } else {
                    assert!(self.delivered.remove(&button), "unmatched release");
                }
                self.received.push((button, down));
                true
            });
            (changed, settled)
        }
    }

    #[test]
    fn w53_trigger_focus_return_pays_mouse_debt_before_same_frame_repress() {
        let map = trigger_buttons();
        let scope = (pads::LegacySeat::NativeXInput { slot: 0, connection: 1 }, 10, 20);
        let current = |sample| Some((scope, &map, sample));
        let lt = triggers(255, 0, false);
        let rt_a = triggers(0, 255, true);
        let neutral = triggers(0, 0, false);
        let mouse = Button::Mouse(1);
        let key = Button::Key(b'F'.into());
        let mut replay = Replay::default();
        assert_eq!(replay.step(current(neutral), true), (true, true));
        assert_eq!(replay.step(current(lt), true), (false, true));
        assert_eq!(replay.step(None, false), (true, false));
        assert_eq!(replay.step(current(lt), false), (true, false));
        assert_eq!(replay.step(current(neutral), false), (false, false));
        assert_eq!(replay.received.as_slice(), [(mouse, true)]);
        // One sample queues both a new key and the same mouse button. The
        // pending release must win even though Key sorts before Mouse.
        replay.release_blocked = true;
        assert_eq!(replay.step(current(rt_a), true), (false, false));
        assert_eq!(replay.received.as_slice(), [(mouse, true)]);
        replay.release_blocked = false;
        assert_eq!(replay.step(current(rt_a), true), (false, true));
        assert_eq!(replay.received.as_slice(), [
            (mouse, true),
            (mouse, false),
            (key, true),
            (mouse, true),
        ]);
        assert_eq!(replay.step(current(rt_a), true), (false, true));
        assert_eq!(replay.received.len(), 4);
        assert_eq!(replay.step(current(neutral), true), (false, true));
        assert_eq!(replay.received.as_slice(), [
            (mouse, true),
            (mouse, false),
            (key, true),
            (mouse, true),
            (key, false),
            (mouse, false),
        ]);
        assert!(replay.delivered.is_empty());
        assert!(replay.ledger.held.is_empty() && replay.ledger.release_due.is_empty());
    }

    #[test]
    fn w53_trigger_switch_with_same_slot_waits_for_neutral_of_new_connection() {
        let map = trigger_buttons();
        let a = (pads::LegacySeat::Shared { slot: 0, device_id: 30, connection: 1 }, 10, 20);
        let b = (pads::LegacySeat::Shared { slot: 0, device_id: 30, connection: 2 }, 10, 20);
        let lt = triggers(255, 0, false);
        let rt = triggers(0, 255, false);
        let both = triggers(255, 255, false);
        let neutral = triggers(0, 0, false);
        let mouse = Button::Mouse(1);
        let mut replay = Replay::default();
        assert_eq!(replay.step(Some((a, &map, neutral)), true), (true, true));
        assert_eq!(replay.step(Some((a, &map, lt)), true), (false, true));
        assert_eq!(replay.step(Some((b, &map, both)), true), (true, true));
        assert_eq!(replay.step(Some((b, &map, both)), true), (false, true));
        assert_eq!(replay.received.as_slice(), [(mouse, true), (mouse, false)]);
        assert_eq!(replay.step(Some((b, &map, rt)), true), (false, true));
        assert_eq!(replay.step(Some((b, &map, both)), true), (false, true));
        // Only the trigger that went neutral and then re-pressed is armed;
        // it releases even though the other trigger is still masked/held.
        assert_eq!(replay.step(Some((b, &map, rt)), true), (false, true));
        assert_eq!(replay.received.as_slice(), [
            (mouse, true), (mouse, false), (mouse, true), (mouse, false),
        ]);
        assert!(replay.delivered.is_empty());
        assert!(replay.ledger.held.is_empty() && replay.ledger.release_due.is_empty());
    }
}
