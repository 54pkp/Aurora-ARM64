//! Events addressed to the mapped layer only. No evdev reads or global grabs.
//! Menu keys use physical navigation codes. Text belongs to the OSK/IME.
use super::{Message, State};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Vec2};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
    globals::GlobalList,
    protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch},
};

pub(super) fn bind(globals: &GlobalList, q: &QueueHandle<State>) -> Option<wl_seat::WlSeat> {
    globals.bind(q, 5..=8, ()).ok()
}

#[derive(Default)]
pub(super) struct Input {
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_focus: Option<bool>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_enter_serial: Option<u32>,
    touch: Option<wl_touch::WlTouch>,
    position: Option<Pos2>,
    finger: Option<(i32, Pos2)>,
    held_keys: Vec<u32>,
    blocked_keys: Vec<u32>,
    held_buttons: Vec<u32>,

}

impl Input {
    // A touch owns the UI pointer, but wl_pointer still reports its own
    // surface-local position. Keep it current for the next mouse click.
    fn pointer_position(&mut self, next: Option<Pos2>) -> Option<Event> {
        self.position = next;
        if self.finger.is_some() {
            return None;
        }
        Some(next.map_or(Event::PointerGone, Event::PointerMoved))
    }

    fn on_pointer_enter(&mut self, serial: u32) {
        self.pointer_enter_serial = Some(serial);
    }

    fn on_pointer_leave(&mut self) {
        self.pointer_enter_serial = None;
        self.held_buttons.clear();
    }

    // A held contact belongs to the old geometry. Its release may retire
    // physical state, but cannot activate a newly configured row.
    pub(super) fn retire_configure(&mut self) {
        self.finger=None;
        self.position=None;
        for key in self.held_keys.drain(..) {
            if !self.blocked_keys.contains(&key) {self.blocked_keys.push(key);}
        }
        self.held_buttons.clear();
    }

    fn keyboard_enter(&mut self, bytes:&[u8]) {
        self.held_keys.clear();
        self.blocked_keys=bytes.chunks_exact(4)
            .map(|b|u32::from_ne_bytes([b[0],b[1],b[2],b[3]])).collect();
    }

    fn new_edge(held:&mut Vec<u32>,code:u32,down:bool)->bool {
        if down {
            if held.contains(&code) {return false;}
            held.push(code); true
        } else if let Some(i)=held.iter().position(|k|*k==code) {
            held.swap_remove(i); true
        } else {false}
    }

    /// Clear any cursor image attached to this layer surface so Sway does not
    /// keep a software cursor plane active over a fullscreen game after menu
    /// hide (which blocks hardware rotated direct scanout on Odin 3).
    pub(super) fn clear_cursor(&self) {
        if let (Some(pointer), Some(serial)) = (&self.pointer, self.pointer_enter_serial) {
            pointer.set_cursor(serial, None, 0, 0);
        }
    }

    /// Caller flushes clear_cursor() on the live connection before releasing.
    pub(super) fn release_on_close(&mut self) {
        self.pointer_enter_serial = None;
        self.position = None;
        self.finger = None;
        if let Some(obj) = self.pointer.take() {
            obj.release();
        }
        if let Some(obj) = self.keyboard.take() {
            obj.release();
        }
        if let Some(obj) = self.touch.take() {
            obj.release();
        }
    }
}

fn pos(x: f64, y: f64) -> Pos2 {
    Pos2::new(x as f32, y as f32)
}
fn click(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }
}
fn nav(code: u32) -> Option<Key> {
    Some(match code {
        1 => Key::Escape,
        28 | 96 => Key::Enter,
        57 => Key::Space,
        59 => Key::F1,
        60 => Key::F2,
        102 => Key::Home,
        103 => Key::ArrowUp,
        104 => Key::PageUp,
        105 => Key::ArrowLeft,
        106 => Key::ArrowRight,
        108 => Key::ArrowDown,
        109 => Key::PageDown,
        _ => return None,
    })
}

impl State {
    fn input(&self, event: Event) {
        self.send(Message::Input(event))
    }
    fn keyboard_focus(&mut self, next: Option<bool>) {
        if self.seat.keyboard_focus == next || (next == Some(false) && self.seat.keyboard_focus != Some(true)) {
            return;
        }
        // A real loss of our seat revokes the in-flight contact. An
        // intentional no-focus lease never pretends to own keyboard focus.
        if self.seat.keyboard_focus == Some(true) && next != Some(true) {
            self.cancel_touch();
            self.seat.retire_configure();
        }
        self.seat.keyboard_focus = next;
        self.send(Message::KeyboardFocus(next));
    }
    fn cancel_touch(&mut self) {
        if self.seat.finger.take().is_some() {
            self.input(Event::PointerGone);
            self.input(click(Pos2::new(-100.0, -100.0), PointerButton::Primary, false));
            self.input(Event::PointerGone);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), conn: &Connection, q: &QueueHandle<Self>) {
        use wl_seat::Capability as Caps;
        if s.phase != super::WorkerPhase::Active {
            return;
        }
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if caps.contains(Caps::Keyboard) {
            s.seat.keyboard.get_or_insert_with(|| seat.get_keyboard(q, ()));
        } else if let Some(obj) = s.seat.keyboard.take() {
            s.keyboard_focus(None);
            obj.release();
        }
        if caps.contains(Caps::Pointer) {
            s.seat.pointer.get_or_insert_with(|| seat.get_pointer(q, ()));
        } else if let Some(obj) = s.seat.pointer.take() {
            if let Some(serial) = s.seat.pointer_enter_serial.take() {
                obj.set_cursor(serial, None, 0, 0);
                let _ = conn.flush();
            }
            obj.release();
            s.seat.position = None;
            s.input(Event::PointerGone);
        }
        if caps.contains(Caps::Touch) {
            s.seat.touch.get_or_insert_with(|| seat.get_touch(q, ()));
        } else if let Some(obj) = s.seat.touch.take() {
            obj.release();
            s.cancel_touch();
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        s: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // One surface per connection. Pointer Leave, touch Up and output
        // migration are not keyboard focus changes. Ignore a retired seat.
        if s.phase != super::WorkerPhase::Active || s.seat.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        if s.navigation.active() {
            // An actual Enter contradicts a no-focus lease. Never combine
            // input from the game seat and the navigation protocol.
            if matches!(event, wl_keyboard::Event::Enter { .. }) { s.navigation.revoke(); }
            return;
        }
        match event {
            wl_keyboard::Event::Enter { ref keys, .. } => {
                s.seat.keyboard_enter(keys);
                return s.keyboard_focus(Some(true));
            }
            wl_keyboard::Event::Leave { .. } => return s.keyboard_focus(Some(false)),
            _ => {}
        }
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(status),
            ..
        } = event
            && s.seat.keyboard_focus==Some(true)
        {
            let down=status==wl_keyboard::KeyState::Pressed;
            if let Some(i)=s.seat.blocked_keys.iter().position(|k|*k==key) {
                if !down {s.seat.blocked_keys.swap_remove(i);}
                return;
            }
            if !Input::new_edge(&mut s.seat.held_keys,key,down) {return;}
            let Some(key)=nav(key) else {return;};
            s.input(Event::Key {
                key,
                physical_key: Some(key),
                pressed: status == wl_keyboard::KeyState::Pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(s: &mut Self, touch: &wl_touch::WlTouch, event: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_touch::Event::*;
        if s.phase != super::WorkerPhase::Active || s.seat.touch.as_ref() != Some(touch) {
            return;
        }
        match event {
            Down { id, x, y, .. } if s.seat.finger.is_none() => {
                let p = pos(x, y);
                s.seat.finger = Some((id, p));
                s.seat.clear_cursor();
                s.input(Event::PointerMoved(p));
                s.input(click(p, PointerButton::Primary, true));
            }
            Motion { id, x, y, .. } if s.seat.finger.is_some_and(|(i, _)| i == id) => {
                let p = pos(x, y);
                s.seat.finger = Some((id, p));
                s.input(Event::PointerMoved(p));
            }
            Up { id, .. } if s.seat.finger.is_some_and(|(i, _)| i == id) => {
                let (_, p) = s.seat.finger.take().unwrap();
                s.input(click(p, PointerButton::Primary, false));
                s.input(Event::PointerGone);
            }
            Cancel => s.cancel_touch(),
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(s: &mut Self, pointer: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), conn: &Connection, _: &QueueHandle<Self>) {
        use wl_pointer::Event::*;
        if s.phase != super::WorkerPhase::Active || s.seat.pointer.as_ref() != Some(pointer) {
            return;
        }
        match event {
            Enter {
                serial,
                surface_x: x,
                surface_y: y,
                ..
            } => {
                // Set this while this enter serial is valid: after Leave the
                // next surface owns the pointer, so a late hide is too late.
                s.seat.on_pointer_enter(serial);
                pointer.set_cursor(serial, None, 0, 0);
                let _ = conn.flush(); // best effort on Enter; teardown checks the flush
                if let Some(event) = s.seat.pointer_position(Some(pos(x, y))) {
                    s.input(event);
                }
            }
            Motion {
                surface_x: x,
                surface_y: y,
                ..
            } => {
                if let Some(event) = s.seat.pointer_position(Some(pos(x, y))) {
                    s.input(event);
                }
            }
            Leave { .. } => {
                s.seat.on_pointer_leave();
                if let Some(event) = s.seat.pointer_position(None) {
                    s.input(event);
                }
            }
            _ if s.seat.finger.is_some() => {}
            Button {
                button,
                state: WEnum::Value(status),
                ..
            } => {
                let Some(p) = s.seat.position else { return };
                if s.seat.pointer_enter_serial.is_none()
                    || !Input::new_edge(&mut s.seat.held_buttons,button,status==wl_pointer::ButtonState::Pressed) {return;}
                let b = match button {
                    0x110 => PointerButton::Primary,
                    0x111 => PointerButton::Secondary,
                    0x112 => PointerButton::Middle,
                    _ => return,
                };
                s.input(click(p, b, status == wl_pointer::ButtonState::Pressed));
            }
            Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                let v = -(value as f32);
                let delta = if axis == wl_pointer::Axis::VerticalScroll {
                    Vec2::new(0.0, v)
                } else {
                    Vec2::new(v, 0.0)
                };
                s.input(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn touch_masks_pointer_events_but_not_motion_or_leave_tracking() {
        let mut seat = Input::default();
        let first = pos(0.5, 0.5);
        let next = pos(1919.5, 1079.5);
        assert!(matches!(seat.pointer_position(Some(first)), Some(Event::PointerMoved(p)) if p == first));
        seat.finger = Some((1, pos(30.0, 40.0)));
        assert!(seat.pointer_position(Some(next)).is_none());
        assert_eq!(seat.position, Some(next));
        assert!(seat.pointer_position(None).is_none());
        assert_eq!(seat.position, None);
        assert_eq!(seat.finger, Some((1, pos(30.0, 40.0))));
        seat.finger = None;
        assert!(matches!(seat.pointer_position(None), Some(Event::PointerGone)));
    }

    #[test]
    fn map_only_menu_navigation() {
        assert_eq!(nav(103), Some(Key::ArrowUp));
        assert_eq!(nav(96), Some(Key::Enter));
        assert_eq!(nav(30), None);
        assert_eq!(nav(116), None);
    }

    #[test]
    fn pointer_enter_serial_tracks_cursor_clear_on_touch_and_close() {
        let mut seat = Input::default();
        assert_eq!(seat.pointer_enter_serial, None);
        seat.on_pointer_enter(42);
        assert_eq!(seat.pointer_enter_serial, Some(42));

        // A new enter always supersedes the old serial, with or without touch.
        seat.finger = Some((1, pos(10.0, 20.0)));
        seat.on_pointer_enter(43);
        assert_eq!(seat.pointer_enter_serial, Some(43));

        // Closing clears tracked serial, position, and active touch state.
        seat.release_on_close();
        assert_eq!(seat.pointer_enter_serial, None);
        assert_eq!(seat.position, None);
        assert_eq!(seat.finger, None);

        // Leave also clears the enter serial.
        seat.on_pointer_enter(55);
        seat.on_pointer_leave();
        assert_eq!(seat.pointer_enter_serial, None);
    }
}

#[cfg(test)]
#[test]
fn w15_configure_retirement_ignores_old_contact_release_and_held_key() {
    let mut input=Input::default();
    input.finger=Some((1,pos(10.0,10.0)));
    input.held_keys.push(57);
    input.held_buttons.push(0x110);
    input.retire_configure();
    assert!(input.finger.is_none() && input.position.is_none());
    assert_eq!(input.blocked_keys,[57]);
    assert!(!Input::new_edge(&mut input.held_buttons,0x110,false));
    assert!(Input::new_edge(&mut input.held_buttons,0x110,true));
    assert!(!Input::new_edge(&mut input.held_buttons,0x110,true));
    input.keyboard_enter(&59_u32.to_ne_bytes());
    assert_eq!(input.blocked_keys,[59]);
}
