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
    touch: Option<wl_touch::WlTouch>,
    position: Option<Pos2>,
    finger: Option<(i32, Pos2)>,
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
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, q: &QueueHandle<Self>) {
        use wl_seat::Capability as Caps;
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
        if s.seat.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        match event {
            wl_keyboard::Event::Enter { .. } => return s.keyboard_focus(Some(true)),
            wl_keyboard::Event::Leave { .. } => return s.keyboard_focus(Some(false)),
            _ => {}
        }
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(status),
            ..
        } = event
            && let Some(key) = nav(key)
        {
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
    fn event(s: &mut Self, _: &wl_touch::WlTouch, event: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_touch::Event::*;
        match event {
            Down { id, x, y, .. } if s.seat.finger.is_none() => {
                let p = pos(x, y);
                s.seat.finger = Some((id, p));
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
    fn event(s: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_pointer::Event::*;
        match event {
            Enter {
                surface_x: x,
                surface_y: y,
                ..
            }
            | Motion {
                surface_x: x,
                surface_y: y,
                ..
            } => {
                if let Some(event) = s.seat.pointer_position(Some(pos(x, y))) {
                    s.input(event);
                }
            }
            Leave { .. } => {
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
}
