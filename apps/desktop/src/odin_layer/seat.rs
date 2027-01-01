//! Events addressed to the mapped layer only. No evdev reads or global grabs.
//! Menu keys use physical navigation codes. Text belongs to the OSK/IME.
use super::{Message, State};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Vec2};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
    globals::{Global, GlobalList},
    protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch},
};

struct Binding {
    global: u32,
    object: wl_seat::WlSeat,
}

fn seat_global(globals: &[Global]) -> Option<(u32, u32)> {
    // Same first-global choice and version bounds as GlobalList::bind.
    let seat = globals.iter().find(|g| g.interface == "wl_seat")?;
    (seat.version >= 5).then_some((seat.name, seat.version.min(8)))
}

#[derive(Default, PartialEq, Eq)]
enum GameTouch {
    #[default]
    None,
    Single,
    Draining,
}

#[derive(Default)]
pub(super) struct Input {
    binding: Option<Binding>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_focus: Option<bool>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_enter_serial: Option<u32>,
    touch: Option<wl_touch::WlTouch>,
    position: Option<Pos2>,
    finger: Option<(i32, Pos2)>,
    held_keys: Vec<u32>,
    blocked_keys: Vec<u32>,
    // The compositor gives separate pointer and touch streams on this seat.
    // A suppressed physical edge must still drain on its own stream, but
    // only the source that actually projected a Down can project its Up.
    pointer_down: Vec<PointerButton>,
    pointer_owners: Vec<PointerButton>,
    touch_ids: Vec<i32>,
    // A second contact on the live native game field invalidates the whole
    // sequence. Keep the projected primary owned (off-surface) until every
    // physical id drains, so neither a late Up nor a mouse edge can adopt it.
    game_touch: GameTouch,
    ordinary_draft_route: bool,
}

impl Input {
    pub(super) fn for_draft_route(ordinary_draft_route: bool) -> Self {
        Self { ordinary_draft_route, ..Self::default() }
    }

    pub(super) fn bind(&mut self, globals: &GlobalList, q: &QueueHandle<State>) {
        self.binding = globals.contents().with_list(|list| {
            let (global, version) = seat_global(list)?;
            Some(Binding { global, object: globals.registry().bind(global, version, q, ()) })
        });
    }

    pub(super) fn proxy(&self) -> Option<&wl_seat::WlSeat> {
        self.binding.as_ref().map(|binding| &binding.object)
    }

    // Snapshot the current visit's actual Wayland object for a dispatch that
    // also needs mutable State. This never creates or selects another seat.
    pub(super) fn clone_current_proxy(&self) -> Option<wl_seat::WlSeat> {
        self.proxy().cloned()
    }

    fn owns_global(&self, global: u32) -> bool {
        self.binding.as_ref().is_some_and(|binding| binding.global == global)
    }

    // While a touch owns the projection, retain only the live native
    // mouse position so the next independent mouse press is still correct.
    fn pointer_position(&mut self, next: Option<Pos2>) -> Option<Event> {
        self.position = next;
        if self.finger.is_some() || self.keyboard_focus == Some(false) {
            return None;
        }
        Some(next.map_or(Event::PointerGone, Event::PointerMoved))
    }

    fn on_pointer_enter(&mut self, serial: u32) {
        self.pointer_enter_serial = Some(serial);
    }

    fn pointer_button(&mut self, code: u32, down: bool) -> Option<Event> {
        let button = match code {
            0x110 => PointerButton::Primary,
            0x111 => PointerButton::Secondary,
            0x112 => PointerButton::Middle,
            _ => return None,
        };
        // Observe even hidden edges from the current wl_pointer. In
        // particular, a release during touch must not get "stuck".
        if !Self::new_edge(&mut self.pointer_down, button, down) {
            return None;
        }
        if down {
            if !self.pointer_live() {
                return None;
            }
            let at = self.position?;
            self.pointer_owners.push(button);
            Some(click(at, button, true))
        } else {
            let i = self.pointer_owners.iter().position(|b| *b == button)?;
            self.pointer_owners.remove(i);
            self.position.map(|at| click(at, button, false))
        }
    }

    fn pointer_live(&self) -> bool {
        self.finger.is_none() && self.pointer_enter_serial.is_some()
            && self.keyboard_focus != Some(false)
    }

    fn on_pointer_leave(&mut self) -> Vec<Event> {
        self.pointer_enter_serial = None;
        self.position = None;
        let owners = std::mem::take(&mut self.pointer_owners);
        // Removing the mouse cannot cancel or move an independent finger.
        if self.finger.is_some() {
            debug_assert!(owners.is_empty());
            Vec::new()
        } else {
            neutral_release(&owners)
        }
    }

    fn pointer_removed(&mut self) -> Vec<Event> {
        self.pointer_down.clear();
        self.on_pointer_leave()
    }

    fn touch_down(&mut self, id: i32, at: Pos2) -> bool {
        let first = self.touch_ids.is_empty();
        if !Self::new_edge(&mut self.touch_ids, id, true)
            || !first || !self.pointer_owners.is_empty() || self.keyboard_focus == Some(false)
        {
            return false;
        }
        self.finger = Some((id, at));
        true
    }

    fn project_touch_down(&mut self, id: i32, at: Pos2, current_editable_field: bool) -> Vec<Event> {
        let active_game_field = self.ordinary_draft_route && current_editable_field;
        let second = self.game_touch == GameTouch::Single && self.touch_ids.len() == 1
            && !self.touch_ids.contains(&id);
        if self.touch_down(id, at) {
            self.game_touch = if active_game_field { GameTouch::Single } else { GameTouch::None };
            vec![Event::PointerMoved(at), click(at, PointerButton::Primary, true)]
        } else if second {
            self.game_touch = GameTouch::Draining;
            // Keep the policy of the admitted first contact even if the field
            // status has changed since its Down. Do not let the overlap
            // downgrade that capture into an in-place release.
            // Gone first retires raw caret/cancel captures, then motion
            // disarms egui's click. Balance the button only on the last Up.
            vec![Event::PointerGone, Event::PointerMoved(neutral_position()), Event::PointerGone]
        } else {
            Vec::new()
        }
    }

    fn touch_motion(&mut self, id: i32, at: Pos2) -> Option<Event> {
        if self.game_touch == GameTouch::Draining { return None; }
        let (owner, old) = self.finger.as_mut()?;
        if *owner != id {
            return None;
        }
        *old = at;
        Some(Event::PointerMoved(at))
    }

    fn touch_up(&mut self, id: i32) -> Option<Event> {
        if !Self::new_edge(&mut self.touch_ids, id, false) { return None; }
        if self.game_touch == GameTouch::Draining {
            if !self.touch_ids.is_empty() { return None; }
            self.game_touch = GameTouch::None;
            self.finger = None;
            return Some(click(neutral_position(), PointerButton::Primary, false));
        }
        if !self.finger.is_some_and(|(owner, _)| owner == id) { return None; }
        self.game_touch = GameTouch::None;
        self.finger.take().map(|(_, at)| click(at, PointerButton::Primary, false))
    }

    fn project_touch_up(&mut self, id: i32) -> Vec<Event> {
        self.touch_up(id).map_or_else(Vec::new, |up| vec![up, Event::PointerGone])
    }

    fn touch_cancel(&mut self) -> Vec<Event> {
        self.game_touch = GameTouch::None;
        self.touch_ids.clear(); // Cancel ends all contacts on this wl_touch.
        if self.finger.take().is_some() {
            neutral_release(&[PointerButton::Primary])
        } else {
            Vec::new()
        }
    }

    // A new geometry or a real focus loss revokes presentation ownership,
    // not the physical contacts. Their eventual release only drains state.
    fn retire_visit(&mut self) -> Vec<PointerButton> {
        self.game_touch = GameTouch::None;
        let mut owners = std::mem::take(&mut self.pointer_owners);
        if self.finger.take().is_some() {
            debug_assert!(owners.is_empty());
            owners.push(PointerButton::Primary);
        }
        self.position = None;
        for key in self.held_keys.drain(..) {
            if !self.blocked_keys.contains(&key) {
                self.blocked_keys.push(key);
            }
        }
        owners
    }

    pub(super) fn retire_configure(&mut self) -> Vec<Event> {
        // Configure already resets the consumer's primary pointer before
        // processing the new epoch. Retire only its other forwarded buttons.
        let mut owners = self.retire_visit();
        owners.retain(|button| *button != PointerButton::Primary);
        if owners.is_empty() { Vec::new() } else { neutral_release(&owners) }
    }

    fn keyboard_enter(&mut self, bytes:&[u8]) {
        self.held_keys.clear();
        self.blocked_keys=bytes.chunks_exact(4)
            .map(|b|u32::from_ne_bytes([b[0],b[1],b[2],b[3]])).collect();
    }

    fn native_keyboard_edge(&mut self, code: u32, down: bool) -> bool {
        if self.keyboard_focus != Some(true) {
            return false;
        }
        if let Some(i) = self.blocked_keys.iter().position(|&key| key == code) {
            if !down { self.blocked_keys.swap_remove(i); }
            return false;
        }
        Self::new_edge(&mut self.held_keys, code, down)
    }

    fn keyboard_edge(&mut self, code: u32, down: bool) -> Option<Event> {
        if !self.native_keyboard_edge(code, down) { return None; }
        let key = nav(code)?;
        // Another admitted physical source keeps the logical key held.
        // Retired sources are blocked above and do not count as owners.
        if self
            .held_keys
            .iter()
            .any(|&held| held != code && nav(held) == Some(key))
        {
            return None;
        }
        Some(Event::Key {
            key,
            physical_key: Some(key),
            pressed: down,
            repeat: false,
            modifiers: Modifiers::NONE,
        })
    }

    fn new_edge<T: PartialEq>(held: &mut Vec<T>, code: T, down: bool) -> bool {
        if down {
            if held.contains(&code) {return false;}
            held.push(code); true
        } else if let Some(i)=held.iter().position(|k| k == &code) {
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
        self.game_touch = GameTouch::None;
        self.pointer_enter_serial = None;
        self.position = None;
        self.finger = None;
        self.touch_ids.clear();
        self.pointer_down.clear();
        self.pointer_owners.clear();
        self.keyboard_focus = None;
        self.held_keys.clear();
        self.blocked_keys.clear();
        if let Some(obj) = self.pointer.take() {
            obj.release();
        }
        if let Some(obj) = self.keyboard.take() {
            obj.release();
        }
        if let Some(obj) = self.touch.take() {
            obj.release();
        }
        if let Some(binding) = self.binding.take() {
            binding.object.release();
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
fn neutral_position() -> Pos2 {
    // Outside signed wl_fixed 24.8 surface coordinates, even under an implicit grab.
    Pos2::new(-16_777_216.0, -16_777_216.0)
}

// Gone alone deliberately leaves egui's drag/button down. Mark the press
// as having moved out of the surface before its non-clicking release.
// Deliver Gone first so raw consumers (including Decky) cancel capture
// before seeing the out-of-bounds movement or the balancing release.
fn neutral_release(buttons: &[PointerButton]) -> Vec<Event> {
    let mut events = vec![Event::PointerGone];
    if !buttons.is_empty() {
        let outside = neutral_position();
        events.push(Event::PointerMoved(outside));
        events.extend(buttons.iter().map(|button| click(outside, *button, false)));
        events.push(Event::PointerGone);
    }
    events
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

// wl_keyboard keys are Linux evdev codes, not XKB offset keycodes.
fn media_key(code: u32) -> Option<eframe::NativeMediaKey> {
    use eframe::NativeMediaKey as Key;
    Some(match code {
        163 => Key::Next,
        164 => Key::Toggle,
        165 => Key::Previous,
        200 | 207 => Key::Play,
        201 => Key::Pause,
        _ => return None,
    })
}

impl State {
    fn input(&self, event: Event) {
        self.send(Message::Input(event))
    }
    pub(super) fn native_inputs(&self, events: Vec<Event>) {
        for event in events {
            self.input(event);
        }
    }

    fn keyboard_focus(&mut self, next: Option<bool>) {
        if self.seat.keyboard_focus == next || (next == Some(false) && self.seat.keyboard_focus != Some(true)) {
            return;
        }
        // A real loss of our seat revokes the in-flight contact. An
        // intentional no-focus lease never pretends to own keyboard focus.
        if self.seat.keyboard_focus == Some(true) && next != Some(true) {
            self.retire_native_visit();
        }
        self.seat.keyboard_focus = next;
        self.send(Message::KeyboardFocus(next));
    }
    fn retire_native_visit(&mut self) {
        let hovered = self.seat.position.is_some();
        let owners = self.seat.retire_visit();
        if hovered || !owners.is_empty() {
            self.native_inputs(neutral_release(&owners));
        }
    }

    pub(super) fn seat_global_removed(&mut self, name: u32, conn: &Connection) {
        if self.phase != super::WorkerPhase::Active || !self.seat.owns_global(name) {
            return;
        }
        self.seat.clear_cursor();
        let _ = conn.flush();
        self.retire_native_visit();
        self.keyboard_focus(None);
        // The text session was created from this exact seat, if present.
        // Do not leave a queued method event targeting a retired seat.
        self.text = None;
        self.seat.release_on_close();
        self.closed = true;
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), conn: &Connection, q: &QueueHandle<Self>) {
        use wl_seat::Capability as Caps;
        if s.phase != super::WorkerPhase::Active || s.closed || s.seat.proxy() != Some(seat) {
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
            let events = s.seat.pointer_removed();
            s.native_inputs(events);
        }
        if caps.contains(Caps::Touch) {
            s.seat.touch.get_or_insert_with(|| seat.get_touch(q, ()));
        } else if let Some(obj) = s.seat.touch.take() {
            obj.release();
            let events = s.seat.touch_cancel();
            s.native_inputs(events);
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
        if s.phase != super::WorkerPhase::Active || s.closed || s.seat.keyboard.as_ref() != Some(keyboard) {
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
        } = event {
            let down = status == wl_keyboard::KeyState::Pressed;
            if let Some(media) = media_key(key) {
                // Reuse the real focus/held/blocked gate, including Enter's
                // already-held keys and Configure retirement. Release drains.
                if s.seat.native_keyboard_edge(key, down) && down {
                    s.media_key(media);
                }
            } else if let Some(event) = s.seat.keyboard_edge(key, down) {
                s.input(event);
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(s: &mut Self, touch: &wl_touch::WlTouch, event: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_touch::Event::*;
        if s.phase != super::WorkerPhase::Active || s.closed || s.seat.touch.as_ref() != Some(touch) {
            return;
        }
        match event {
            Down { id, x, y, .. } => {
                let at = pos(x, y);
                // Only a currently configured game keyboard with a positively
                // classified editable Wayland field gets overlap cancellation.
                // Menus, fallback, protected and passive layers keep their policy.
                let game = s.input_current()
                    && s.text.as_ref().is_some_and(|t| t.status() == super::text::Status::Active);
                let events = s.seat.project_touch_down(id, at, game);
                if matches!(events.first(), Some(Event::PointerMoved(_))) { s.seat.clear_cursor(); }
                s.native_inputs(events);
            }
            Motion { id, x, y, .. } => {
                if let Some(event) = s.seat.touch_motion(id, pos(x, y)) {
                    s.input(event);
                }
            }
            Up { id, .. } => {
                let events = s.seat.project_touch_up(id);
                s.native_inputs(events);
            }
            Cancel => {
                let events = s.seat.touch_cancel();
                s.native_inputs(events);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(s: &mut Self, pointer: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), conn: &Connection, _: &QueueHandle<Self>) {
        use wl_pointer::Event::*;
        if s.phase != super::WorkerPhase::Active || s.closed || s.seat.pointer.as_ref() != Some(pointer) {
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
                if s.seat.pointer_enter_serial.is_some()
                    && let Some(event) = s.seat.pointer_position(Some(pos(x, y)))
                {
                    s.input(event);
                }
            }
            Leave { .. } => {
                let events = s.seat.on_pointer_leave();
                s.native_inputs(events);
            }
            Button {
                button,
                state: WEnum::Value(status),
                ..
            } => {
                if let Some(event) = s.seat.pointer_button(button, status == wl_pointer::ButtonState::Pressed) {
                    s.input(event);
                }
            }
            Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } if s.seat.pointer_live() => {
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

// Offline packets enter the same projection used by wl_touch::Dispatch;
// no compositor object, input method, or real text endpoint is constructed.
#[cfg(test)]
pub(crate) struct GameSeatFixture(Input);

#[cfg(test)]
impl Default for GameSeatFixture {
    fn default() -> Self { Self(Input::for_draft_route(true)) }
}

#[cfg(test)]
impl GameSeatFixture {
    pub(crate) fn down(&mut self, id: i32, at: Pos2) -> Vec<Event> {
        self.0.project_touch_down(id, at, true)
    }
    pub(crate) fn up(&mut self, id: i32) -> Vec<Event> {
        self.0.project_touch_up(id)
    }
    pub(crate) fn cancel(&mut self) -> Vec<Event> {
        self.0.touch_cancel()
    }
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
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
    fn m31g_native_second_touch_retires_game_draft_caret_seat() {
        let a = pos(200.0, 250.0);
        let b = pos(300.0, 275.0);
        use super::super::{KeyboardTarget, Owner};
        let target = KeyboardTarget::hotkey(Owner::Game(1), false);
        assert!(target.ordinary_hotkey_draft);
        assert!(!KeyboardTarget::hotkey(Owner::Game(1), true).ordinary_hotkey_draft);
        assert!(!KeyboardTarget::hotkey(Owner::Demo, false).ordinary_hotkey_draft);
        let mut seat = Input::for_draft_route(target.ordinary_hotkey_draft);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut project = |events| {
            let mut buttons = (false, false);
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                buttons = ui.input(|i| (i.pointer.primary_down(), i.pointer.any_click()));
            });
            textures.finish(&mut out);
            buttons
        };
        seat.on_pointer_enter(1);
        let _ = seat.pointer_position(Some(b));
        let down = seat.project_touch_down(10, a, true);
        assert!(matches!(down.as_slice(), [
            Event::PointerMoved(p), Event::PointerButton { pos, pressed: true, .. }
        ] if *p == a && *pos == a));
        assert_eq!(project(down), (true, false));
        assert!(seat.project_touch_down(10, a, true).is_empty()); // duplicate is not overlap
        let loss = seat.project_touch_down(11, b, true);
        assert!(matches!(loss.as_slice(), [
            Event::PointerGone, Event::PointerMoved(p), Event::PointerGone
        ] if *p == neutral_position()));
        assert_eq!(project(loss), (true, false));
        assert!(seat.touch_motion(10, a).is_none() && seat.touch_motion(11, b).is_none());
        assert!(seat.project_touch_up(10).is_empty()); // first finger cannot click
        assert!(seat.pointer_button(0x110, true).is_none()); // never replay on touch drain
        assert!(seat.project_touch_down(12, a, true).is_empty());
        assert!(seat.project_touch_up(11).is_empty());
        let drain = seat.project_touch_up(12);
        assert!(matches!(drain.as_slice(), [
            Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone
        ] if *pos == neutral_position()));
        assert_eq!(project(drain), (false, false), "balanced without an egui click");
        assert!(seat.project_touch_up(10).is_empty());
        assert!(seat.pointer_button(0x110, false).is_none());
        assert!(matches!(seat.pointer_button(0x110, true), Some(Event::PointerButton { pos, pressed: true, .. }) if pos == b));
        assert!(seat.project_touch_down(15, a, true).is_empty());
        assert!(seat.project_touch_down(16, b, true).is_empty());
        assert!(seat.project_touch_up(15).is_empty() && seat.project_touch_up(16).is_empty());
        assert!(matches!(seat.pointer_button(0x110, false), Some(Event::PointerButton { pos, pressed: false, .. }) if pos == b));
        // An ordinary layer still clicks at the first finger, even with an overlap.
        assert!(!seat.project_touch_down(10, a, false).is_empty());
        assert!(seat.project_touch_down(11, b, false).is_empty());
        assert!(matches!(seat.project_touch_up(10).as_slice(), [
            Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone
        ] if *pos == a));
        assert!(seat.project_touch_up(11).is_empty());
        // A private/API/ordinary menu route cannot opt in even if the
        // underlying compositor field reports Active.
        let api = KeyboardTarget::steamworks(Owner::Game(1), None);
        assert!(!api.ordinary_hotkey_draft);
        let mut other = Input::for_draft_route(api.ordinary_hotkey_draft);
        assert!(!other.project_touch_down(1, a, true).is_empty());
        assert!(other.project_touch_down(2, b, true).is_empty());
        assert!(matches!(other.project_touch_up(1).as_slice(), [
            Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone
        ] if *pos == a));
        assert!(other.project_touch_up(2).is_empty());
        // Neither a contact begun on a non-active field nor one retired by a
        // configure can arm the replacement's multi-touch policy.
        assert!(!seat.project_touch_down(20, a, false).is_empty());
        assert!(seat.project_touch_down(21, b, true).is_empty());
        assert!(matches!(seat.project_touch_up(20).as_slice(), [
            Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone
        ] if *pos == a));
        assert!(seat.project_touch_up(21).is_empty());
        assert!(!seat.project_touch_down(30, a, true).is_empty());
        assert!(!seat.project_touch_down(31, b, true).is_empty());
        assert!(seat.retire_configure().is_empty());
        assert!(seat.project_touch_up(30).is_empty() && seat.project_touch_up(31).is_empty());
        assert!(!seat.project_touch_down(40, a, true).is_empty());
        assert!(!seat.project_touch_down(41, b, true).is_empty());
        assert!(seat.project_touch_up(41).is_empty()); // reverse release order, no adoption
        assert!(matches!(seat.project_touch_up(40).as_slice(), [
            Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone
        ] if *pos == neutral_position()));
    }


    fn m46z_frame(ctx: &egui::Context, events: Vec<Event>) -> (bool, bool) {
        let mut observed = (false, false);
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            observed = ui.input(|i| (i.pointer.primary_down(), i.pointer.any_click()));
        });
        crate::test_textures::finish_frame(ctx, &mut output);
        observed
    }

    #[test]
    fn m46z_retiring_field_cannot_downgrade_an_admitted_game_overlap() {
        for primary_first in [true, false] {
            let ctx = egui::Context::default();
            let mut input = Input::for_draft_route(true);
            let a = pos(200.0, 250.0);
            let b = pos(320.0, 260.0);
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(7, a, true)), (true, false));
            // A duplicate packet after the status transition is still not overlap.
            assert!(input.project_touch_down(7, a, false).is_empty());
            let overlap = input.project_touch_down(8, b, false);
            let retired = matches!(overlap.as_slice(), [
                Event::PointerGone, Event::PointerMoved(p), Event::PointerGone
            ] if *p == neutral_position());
            assert_eq!(m46z_frame(&ctx, overlap), (true, false));
            let forwarded_old_motion = input.touch_motion(7, a).is_some();
            let (early, late) = if primary_first { (7, 8) } else { (8, 7) };
            let early_result = m46z_frame(&ctx, input.project_touch_up(early));
            let late_result = m46z_frame(&ctx, input.project_touch_up(late));
            assert!(
                retired && !forwarded_old_motion && early_result == (true, false)
                    && late_result == (false, false),
                "old capture was not neutralized: primary_first={primary_first}, \
                 retired={retired}, old_motion={forwarded_old_motion}, early={early_result:?}, late={late_result:?}"
            );
            // Only a fresh contact can click once the entire sequence drains.
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(9, a, true)), (true, false));
            assert_eq!(m46z_frame(&ctx, input.project_touch_up(9)), (false, true));
        }
    }

    #[test]
    fn m46z_touch_cancel_or_capability_loss_balances_after_a_partial_lift() {
        let a = pos(200.0, 250.0);
        let b = pos(320.0, 260.0);
        for early in [7, 8] {
            let ctx = egui::Context::default();
            let mut input = Input::for_draft_route(true);
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(7, a, true)), (true, false));
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(8, b, true)), (true, false));
            assert!(input.project_touch_up(early).is_empty());
            assert!(input.pointer_removed().is_empty(), "independent mouse loss cannot end touch");
            // The Cancel packet and Touch capability removal use this exact reducer.
            let cancel = input.touch_cancel();
            assert!(matches!(cancel.as_slice(), [Event::PointerGone, Event::PointerMoved(p),
                Event::PointerButton { pos, pressed: false, .. }, Event::PointerGone]
                if *p == neutral_position() && *pos == neutral_position()));
            assert_eq!(m46z_frame(&ctx, cancel), (false, false));
            assert!(input.touch_cancel().is_empty());
            assert!(input.touch_motion(7, a).is_none() && input.touch_motion(8, b).is_none());
            assert!(input.project_touch_up(7).is_empty() && input.project_touch_up(8).is_empty());
            // A replacement capability can begin a real new sequence, including id reuse.
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(7, a, true)), (true, false));
            assert_eq!(m46z_frame(&ctx, input.project_touch_up(7)), (false, true));
        }
    }

    #[test]
    fn m46z_overlap_does_not_enroll_a_passive_or_noneditable_first_touch() {
        let a = pos(200.0, 250.0);
        let b = pos(320.0, 260.0);
        for (ordinary, first_active, second_active) in [
            (false, true, false), (false, true, true), (true, false, true)
        ] {
            let ctx = egui::Context::default();
            let mut input = Input::for_draft_route(ordinary);
            assert_eq!(m46z_frame(&ctx, input.project_touch_down(7, a, first_active)), (true, false));
            assert!(input.project_touch_down(8, b, second_active).is_empty());
            assert!(input.project_touch_up(8).is_empty());
            assert_eq!(m46z_frame(&ctx, input.project_touch_up(7)), (false, true));
        }
    }


    #[test]
    fn m49l_same_size_configure_drains_both_old_contacts_before_reusing_an_id() {
        for first_release in [21, 22] {
            let mut seat = Input::for_draft_route(true);
            let old = pos(60.0, 70.0);
            let new = pos(240.0, 180.0);
            let ctx = egui::Context::default();
            assert_eq!(m46z_frame(&ctx, seat.project_touch_down(21, old, true)), (true, false));
            assert!(seat.touch_motion(21, new).is_some());
            assert_eq!(m46z_frame(&ctx, seat.project_touch_down(22, new, true)), (true, false));
            // Configure retires the projection; it must not forget which physical
            // contacts are still held. The host separately resets its input.
            assert!(seat.retire_configure().is_empty());
            assert!(seat.finger.is_none());
            assert_eq!(seat.touch_ids, [21, 22]);
            assert!(seat.touch_motion(21, new).is_none());
            assert!(seat.project_touch_up(first_release).is_empty());
            assert!(seat.project_touch_down(first_release, new, true).is_empty());
            let other = if first_release == 21 { 22 } else { 21 };
            assert!(seat.project_touch_up(other).is_empty());
            assert!(seat.touch_motion(first_release, new).is_none());
            assert!(seat.project_touch_up(first_release).is_empty());
            assert!(seat.touch_ids.is_empty());

            // New consumer input state at the replacement geometry.
            let next = egui::Context::default();
            assert_eq!(m46z_frame(&next, seat.project_touch_down(21, new, true)), (true, false));
            assert_eq!(m46z_frame(&next, seat.project_touch_up(21)), (false, true));
            assert!(seat.project_touch_up(21).is_empty());
        }
    }

    #[test]
    fn m49l_close_drops_an_active_drag_and_only_a_new_contact_can_click() {
        let mut seat = Input::for_draft_route(true);
        let start = pos(60.0, 70.0);
        let end = pos(240.0, 180.0);
        let old = egui::Context::default();
        assert_eq!(m46z_frame(&old, seat.project_touch_down(7, start, true)), (true, false));
        let drag = seat.touch_motion(7, end).unwrap();
        assert_eq!(m46z_frame(&old, vec![drag]), (true, false));

        // The old surface is closed, not released onto the next page.
        seat.release_on_close();
        seat.release_on_close();
        assert!(seat.finger.is_none() && seat.touch_ids.is_empty());
        assert!(seat.touch_motion(7, end).is_none());
        assert!(seat.project_touch_up(7).is_empty());
        assert!(seat.touch_cancel().is_empty());

        let new = egui::Context::default();
        assert_eq!(m46z_frame(&new, seat.project_touch_down(7, end, true)), (true, false));
        assert_eq!(m46z_frame(&new, seat.project_touch_up(7)), (false, true));
        assert!(seat.project_touch_up(7).is_empty());
    }

    #[test]
    fn w52_seat_touch_owner_mouse_first_drains_other_contacts() {
        let mut input = Input::default();
        let mouse = pos(40.0, 60.0);
        let finger = pos(300.0, 250.0);
        input.on_pointer_enter(1);
        assert!(input.pointer_position(Some(mouse)).is_some());
        assert!(matches!(input.pointer_button(0x110, true), Some(Event::PointerButton {pos, pressed: true, ..}) if pos == mouse));
        assert!(!input.touch_down(9, finger));
        assert!(input.touch_motion(9, finger).is_none());
        assert!(matches!(input.pointer_button(0x110, false), Some(Event::PointerButton {pos, pressed: false, ..}) if pos == mouse));
        assert!(!input.touch_down(10, finger)); // not a fresh touch sequence
        assert!(input.touch_up(9).is_none());
        assert!(input.touch_up(10).is_none());
        assert!(input.touch_down(9, finger)); // reused only after its genuine Up
        assert!(matches!(input.touch_up(9), Some(Event::PointerButton {pos, pressed: false, ..}) if pos == finger));
    }

    #[test]
    fn w52_seat_touch_owner_touch_first_no_mouse_replay_or_wrong_up() {
        let mut input = Input::default();
        let mouse = pos(30.0, 30.0);
        let finger = pos(200.0, 250.0);
        input.on_pointer_enter(4);
        assert!(input.pointer_position(Some(mouse)).is_some());
        assert!(input.touch_down(1, finger));
        assert!(!input.touch_down(2, mouse));
        assert!(input.touch_motion(2, mouse).is_none());
        assert!(!input.pointer_live());
        assert!(input.pointer_button(0x110, true).is_none());
        assert!(input.pointer_button(0x110, false).is_none());
        assert!(input.pointer_button(0x110, true).is_none());
        assert!(input.on_pointer_leave().is_empty());
        input.on_pointer_enter(5);
        assert!(input.pointer_position(Some(mouse)).is_none());
        assert!(input.touch_up(2).is_none());
        assert!(matches!(input.touch_motion(1, finger), Some(Event::PointerMoved(p)) if p == finger));
        assert!(input.touch_up(1).is_some());
        assert!(input.pointer_button(0x110, true).is_none()); // held across touch
        assert!(input.pointer_button(0x110, false).is_none());
        assert!(matches!(input.pointer_button(0x110, true), Some(Event::PointerButton {pos, pressed: true, ..}) if pos == mouse));
    }

    #[test]
    fn w52_seat_touch_owner_loss_retires_one_source_and_old_edges() {
        let mut input = Input::default();
        let at = pos(20.0, 20.0);
        input.on_pointer_enter(1);
        assert!(input.pointer_position(Some(at)).is_some());
        assert!(input.pointer_button(0x111, true).is_some());
        let events = input.pointer_removed();
        assert!(matches!(events.as_slice(), [Event::PointerGone, Event::PointerMoved(_),
            Event::PointerButton { button: PointerButton::Secondary, pressed: false, .. }, Event::PointerGone]));
        assert!(input.pointer_button(0x111, false).is_none());

        assert!(input.touch_down(1, at));
        assert!(input.pointer_removed().is_empty()); // not a touch cancel
        assert!(!input.touch_down(2, at));
        assert_eq!(input.retire_visit(), [PointerButton::Primary]);
        input.keyboard_focus = Some(false);
        assert!(!input.touch_down(3, at)); // did not regain the visit
        input.keyboard_focus = Some(true);
        assert!(input.touch_up(1).is_none());
        assert!(input.touch_up(2).is_none());
        assert!(input.touch_up(3).is_none());
        assert!(input.touch_down(1, at));
        assert_eq!(input.touch_cancel().len(), 4);
        assert!(input.touch_cancel().is_empty());
        assert!(input.touch_up(1).is_none());

        input.release_on_close();
        assert!(input.proxy().is_none() && !input.owns_global(1));
        assert!(input.pointer_down.is_empty() && input.touch_ids.is_empty());
    }

    #[test]
    fn w52_seat_touch_owner_pointer_cancel_balances_egui_without_click() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut input = Input::default();
        let at = pos(60.0, 60.0);
        input.on_pointer_enter(1);
        let motion = input.pointer_position(Some(at)).unwrap();
        let primary = input.pointer_button(0x110, true).unwrap();
        let secondary = input.pointer_button(0x111, true).unwrap();
        let mut frame_output = ctx.run_ui(egui::RawInput { events: vec![motion, primary, secondary], ..Default::default() }, |ui| {
            ui.input(|i| assert!(i.pointer.primary_down() && i.pointer.button_down(PointerButton::Secondary)));
        });
        textures.finish(&mut frame_output);
        let mut frame_output = ctx.run_ui(egui::RawInput { events: input.on_pointer_leave(), ..Default::default() }, |ui| {
            ui.input(|i| {
                assert!(!i.pointer.any_click() && !i.pointer.any_down());
                assert!(i.pointer.button_released(PointerButton::Primary));
                assert!(i.pointer.button_released(PointerButton::Secondary));
            });
        });
        textures.finish(&mut frame_output);
        input.on_pointer_enter(2);
        assert!(input.pointer_position(Some(at)).is_some());
        // A duplicate Down and both former releases cannot claim a new row.
        assert!(input.pointer_button(0x110, true).is_none());
        assert!(input.pointer_button(0x110, false).is_none());
        assert!(input.pointer_button(0x111, false).is_none());
        let down = input.pointer_button(0x110, true).unwrap();
        let up = input.pointer_button(0x110, false).unwrap();
        let mut frame_output = ctx.run_ui(egui::RawInput { events: vec![down, up], ..Default::default() }, |ui| {
            ui.input(|i| assert!(i.pointer.button_clicked(PointerButton::Primary)));
        });
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w52_fallback_commit_proxy_is_absent_without_a_binding_or_after_release() {
        // No compositor or actual input: absence must stay absence, including
        // the unbound passive visit and cleanup path.
        let mut input = Input::default();
        assert!(input.clone_current_proxy().is_none());
        input.release_on_close();
        assert!(input.clone_current_proxy().is_none());
        assert!(input.proxy().is_none());
    }

    #[test]
    fn w52_seat_touch_owner_global_uses_exact_first_seat_name_and_version() {
        let global = |name, interface: &str, version| Global {name, interface: interface.into(), version};
        assert_eq!(seat_global(&[global(1, "wl_output", 8), global(2, "wl_seat", 9), global(3, "wl_seat", 5)]), Some((2, 8)));
        assert_eq!(seat_global(&[global(2, "wl_seat", 4), global(3, "wl_seat", 8)]), None);
        assert_eq!(seat_global(&[global(1, "wl_output", 8)]), None);
    }

    #[test]
    fn map_only_menu_navigation() {
        assert_eq!(nav(103), Some(Key::ArrowUp));
        assert_eq!(nav(96), Some(Key::Enter));
        assert_eq!(nav(30), None);
        assert_eq!(nav(116), None);
    }

    fn assert_keyboard_edge(event: Option<Event>, logical: Key, down: bool) {
        assert!(matches!(
            event,
            Some(Event::Key {
                key, physical_key: Some(physical), pressed, repeat: false, modifiers,
            }) if key == logical && physical == logical && pressed == down
                && modifiers == Modifiers::NONE
        ), "expected {logical:?} pressed={down}");
    }

    #[test]
    fn w52_dual_enter_first_press_and_last_release_in_either_order() {
        for (first, second) in [(28, 96), (96, 28)] {
            for (release, last) in [(first, second), (second, first)] {
                let mut input = Input { keyboard_focus: Some(true), ..Input::default() };
                assert_keyboard_edge(input.keyboard_edge(first, true), Key::Enter, true);
                assert!(input.keyboard_edge(second, true).is_none());
                assert!(input.keyboard_edge(release, false).is_none());
                assert!(input.keyboard_edge(last, true).is_none()); // still held
                assert_keyboard_edge(input.keyboard_edge(last, false), Key::Enter, false);
                assert!(input.held_keys.is_empty());
            }
        }
    }

    #[test]
    fn w52_dual_enter_configure_retires_both_old_sources() {
        let mut input = Input { keyboard_focus: Some(true), ..Input::default() };
        assert_keyboard_edge(input.keyboard_edge(28, true), Key::Enter, true);
        assert!(input.keyboard_edge(96, true).is_none());
        assert!(input.retire_configure().is_empty());
        assert!(input.held_keys.is_empty());
        assert_eq!(input.blocked_keys, [28, 96]);
        assert!(input.keyboard_edge(28, true).is_none());
        assert!(input.keyboard_edge(96, true).is_none());
        assert!(input.keyboard_edge(96, false).is_none());
        assert_keyboard_edge(input.keyboard_edge(96, true), Key::Enter, true);
        assert!(input.keyboard_edge(28, false).is_none()); // old Up, not the fresh 96 owner's Up
        assert!(input.keyboard_edge(28, true).is_none()); // joins the fresh visit
        assert!(input.keyboard_edge(96, false).is_none());
        assert_keyboard_edge(input.keyboard_edge(28, false), Key::Enter, false);
        assert!(input.blocked_keys.is_empty() && input.held_keys.is_empty());
    }

    #[test]
    fn w52_dual_enter_refocus_blocks_snapshot_without_stealing_new_edge() {
        for (stale, fresh) in [(28_u32, 96), (96_u32, 28)] {
            let mut input = Input { keyboard_focus: Some(true), ..Input::default() };
            assert_keyboard_edge(input.keyboard_edge(stale, true), Key::Enter, true);
            assert!(input.keyboard_edge(fresh, true).is_none());
            assert!(input.retire_visit().is_empty());
            input.keyboard_focus = Some(false);
            assert!(input.keyboard_edge(fresh, false).is_none());
            assert!(input.keyboard_edge(fresh, true).is_none());
            input.keyboard_enter(&stale.to_ne_bytes());
            input.keyboard_focus = Some(true);
            assert!(input.held_keys.is_empty());
            assert_eq!(input.blocked_keys, [stale]);
            assert!(input.keyboard_edge(stale, true).is_none());
            assert_keyboard_edge(input.keyboard_edge(fresh, true), Key::Enter, true);
            assert!(input.keyboard_edge(stale, false).is_none());
            assert_keyboard_edge(input.keyboard_edge(fresh, false), Key::Enter, false);
            assert!(input.blocked_keys.is_empty());
        }
    }

    #[test]
    fn w52_native_media_edges_require_current_real_keyboard_focus() {
        use eframe::NativeMediaKey as Media;
        let mut input=Input::default();
        assert_eq!(media_key(164),Some(Media::Toggle));
        assert_eq!(media_key(163),Some(Media::Next));
        assert_eq!(media_key(165),Some(Media::Previous));
        assert_eq!(media_key(200),Some(Media::Play));
        assert_eq!(media_key(201),Some(Media::Pause));
        assert_eq!(media_key(207),Some(Media::Play));
        for code in [28, 119, 166, 115] { assert_eq!(media_key(code),None); }
        assert!(!input.native_keyboard_edge(164,true));
        input.keyboard_enter(&164_u32.to_ne_bytes());
        input.keyboard_focus=Some(true);
        assert!(!input.native_keyboard_edge(164,true));
        assert!(!input.native_keyboard_edge(164,false));
        assert!(input.native_keyboard_edge(164,true));
        assert!(!input.native_keyboard_edge(164,true));
        assert!(input.native_keyboard_edge(164,false));
        assert!(!input.native_keyboard_edge(164,false));
        assert!(input.native_keyboard_edge(164,true));
        let _=input.retire_configure();
        assert!(!input.native_keyboard_edge(164,true));
        assert!(!input.native_keyboard_edge(164,false));
        assert!(input.native_keyboard_edge(164,true));
        assert!(input.native_keyboard_edge(164,false));
        assert_keyboard_edge(input.keyboard_edge(28,true),Key::Enter,true);
        assert_keyboard_edge(input.keyboard_edge(28,false),Key::Enter,false);
    }

    #[test]
    fn w52_dual_enter_duplicate_edges_and_other_navigation_are_unchanged() {
        let mut input = Input { keyboard_focus: Some(true), ..Input::default() };
        for code in [28, 96] {
            assert!(input.keyboard_edge(code, false).is_none());
            assert_keyboard_edge(input.keyboard_edge(code, true), Key::Enter, true);
            assert!(input.keyboard_edge(code, true).is_none());
            assert_keyboard_edge(input.keyboard_edge(57, true), Key::Space, true);
            assert_keyboard_edge(input.keyboard_edge(57, false), Key::Space, false);
            assert!(input.keyboard_edge(30, true).is_none()); // ordinary text is not menu navigation
            assert!(input.keyboard_edge(30, false).is_none());
            assert_keyboard_edge(input.keyboard_edge(code, false), Key::Enter, false);
        }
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
    let at = pos(10.0, 10.0);
    assert!(input.touch_down(1, at));
    input.on_pointer_enter(42);
    assert!(input.pointer_position(Some(at)).is_none());
    assert!(input.pointer_button(0x110, true).is_none());
    input.held_keys.push(57);
    assert!(input.retire_configure().is_empty()); // primary already reset by Configure
    assert!(input.finger.is_none() && input.position.is_none());
    assert_eq!(input.blocked_keys,[57]);
    assert!(input.touch_up(1).is_none());
    assert!(input.pointer_position(Some(at)).is_some());
    assert!(input.pointer_button(0x110, true).is_none());
    assert!(input.pointer_button(0x110, false).is_none());
    assert!(input.pointer_button(0x110, true).is_some());
    assert!(input.pointer_button(0x110, true).is_none());
    input.keyboard_enter(&59_u32.to_ne_bytes());
    assert_eq!(input.blocked_keys,[59]);
}
