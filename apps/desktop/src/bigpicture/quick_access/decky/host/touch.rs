//! Map the single primary contact into the rendered WebKit page. The
//! compositor can deliver a complete swipe between two egui frames.
use egui::{Event, InputState, PointerButton, Pos2, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase};

use super::super::renderer::presentation::TextureHitMap;

type Point = [i32; 2];
// Match touchSlop in packaging/odin3/decky/ui/focus.js, in CSS pixels.
const SLOP: i32 = 8;
// Even a backlog of distinct taps must leave room in the 40-slot host queue.
const MAX_STARTS: usize = 4;

// egui-winit can project a touch as an anonymous pointer after its raw down.
// Keep the real device/contact as the owner; the Odin layer has already
// paired its wl_touch ID and exposes just the pointer-only stream.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContactSource {
    Pointer,
    Touch(TouchDeviceId, TouchId),
}

enum Edge {
    Down(ContactSource, Pos2),
    Move(ContactSource, Pos2),
    Up(ContactSource, Pos2),
    Cancel(ContactSource, bool),
    Gone,
}

/// Consume only the adjacent egui-winit projection of a raw touch event.
/// A secondary raw start without a projected press cannot take the slot.
fn contact_edge(event: &Event, remaining: &mut &[Event]) -> Option<Edge> {
    let pointer = ContactSource::Pointer;
    Some(match *event {
        Event::Touch { device_id, id, phase, pos, .. } => {
            let source = ContactSource::Touch(device_id, id);
            match phase {
                TouchPhase::Start => {
                    let [Event::PointerMoved(moved), Event::PointerButton {
                        button: PointerButton::Primary, pressed: true, pos: pressed, ..
                    }, rest @ ..] = *remaining else { return None };
                    if *moved != pos || *pressed != pos {
                        return None;
                    }
                    *remaining = rest;
                    Edge::Down(source, pos)
                }
                TouchPhase::Move => {
                    if let [Event::PointerMoved(moved), rest @ ..] = *remaining
                        && *moved == pos
                    {
                        *remaining = rest;
                    }
                    Edge::Move(source, pos)
                }
                TouchPhase::End => {
                    // The projected up may use the last cursor location, not
                    // the terminating touch location. A real mouse can have
                    // moved the cursor since this finger last moved.
                    match *remaining {
                        [Event::PointerButton {
                            button: PointerButton::Primary, pressed: false, ..
                        }, Event::PointerGone, rest @ ..]
                        | [Event::PointerGone, rest @ ..] => *remaining = rest,
                        _ => {}
                    }
                    Edge::Up(source, pos)
                }
                TouchPhase::Cancel => {
                    let projected = if let [Event::PointerGone, rest @ ..] = *remaining {
                        *remaining = rest;
                        true
                    } else {
                        false
                    };
                    Edge::Cancel(source, projected)
                }
            }
        }
        Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } => {
            if pressed { Edge::Down(pointer, pos) } else { Edge::Up(pointer, pos) }
        }
        Event::PointerMoved(pos) => Edge::Move(pointer, pos),
        Event::PointerGone => Edge::Gone,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(super) struct Contact {
    source: ContactSource,
    origin: Point,
    pub(super) last: Point,
    surface: Surface,
    frame: u64,
    native_scale: Option<f32>,
    origin_pos: Pos2,
    last_pos: Pos2,
    dragged: bool,
}

impl Contact {
    #[cfg(test)]
    pub(super) fn new(origin: Point, rect: Rect) -> Self {
        Self::capture(
            ContactSource::Pointer,
            origin,
            rect.min,
            Surface {
                rect,
                clip: rect,
                cover: None,
                size: [1, 1],
                scale: 1.0,
            },
            0,
            None,
        )
    }

    fn capture(
        source: ContactSource,
        origin: Point,
        pos: Pos2,
        surface: Surface,
        frame: u64,
        native_scale: Option<f32>,
    ) -> Self {
        Self {
            source,
            origin,
            last: origin,
            surface,
            frame,
            native_scale,
            origin_pos: pos,
            last_pos: pos,
            dragged: false,
        }
    }

    fn continues(
        &mut self,
        hit: TextureHitMap,
        surface: Surface,
        frame: u64,
        native_scale: Option<f32>,
    ) -> bool {
        let continuous = self.frame.checked_add(1) == Some(frame)
            && self.surface == surface
            && self.native_scale == native_scale
            && hit.contains(self.origin_pos)
            && hit.contains(self.last_pos);
        if continuous {
            self.frame = frame;
        }
        continuous
    }

    fn beyond_slop(&self, [x, y]: Point) -> bool {
        (x - self.origin[0]).pow(2) + (y - self.origin[1]).pow(2) > SLOP * SLOP
    }
}

#[derive(Default)]
pub(super) struct Batch {
    pub(super) events: Vec<(&'static str, Point)>,
    pub(super) wheel: Option<(Point, f32)>,
    // None keeps a pending controller gesture. A new contact invalidates it.
    pub(super) tap: Option<bool>,
}

impl Batch {
    fn cancel(&mut self, contact: &mut Option<Contact>) {
        if let Some(c) = contact.take() {
            self.events.push(("cancel", c.last));
            self.tap = Some(false);
        }
    }
}

/// One actual painted WebKit surface in the host route.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Surface {
    pub(super) rect: Rect,
    pub(super) clip: Rect,
    pub(super) cover: Option<Rect>,
    pub(super) size: [u32; 2],
    pub(super) scale: f32,
}

pub(super) struct WheelWitness {
    frame: u64,
    surface: Surface,
    native_scale: Option<f32>,
    position: Pos2,
    input: InputState,
    // Raw OS momentum is a continuation, not a new wheel origin. Reuse
    // the native drawer's existing 150ms trackpad continuity window.
    last_trackpad: Option<f64>,
}

fn pointer_sample(event: &Event) -> Option<Option<Pos2>> {
    match *event {
        Event::PointerMoved(pos) | Event::PointerButton { pos, .. } => Some(Some(pos)),
        Event::PointerGone | Event::Touch { phase: TouchPhase::Cancel, .. } => Some(None),
        _ => None,
    }
}

/// A smooth delta may include multiple raw samples. Its final pointer is not
/// an origin witness if the pointer was subsequently moved into this target.
fn wheel_samples_stay_at(events: &[Event], first: usize, final_pos: Pos2, prior_pos: Option<Pos2>) -> bool {
    let mut after = events[first + 1..].iter().filter_map(pointer_sample);
    let Some(next) = after.next() else {
        // No later positional event can have changed the final point.
        return true;
    };
    let before = events[..first].iter().rev().find_map(pointer_sample).unwrap_or(prior_pos);
    before == Some(final_pos) && next == Some(final_pos) && after.all(|pos| pos == Some(final_pos))
}

fn is_wheel_edge(event: &Event) -> bool {
    matches!(event, Event::MouseWheel { delta, .. } if delta.is_finite())
}

pub(super) fn collect(
    contact: &mut Option<Contact>,
    wheel: &mut Option<WheelWitness>,
    frame: u64,
    input: &InputState,
    options: egui::InputOptions,
    surface: Surface,
) -> Batch {
    collect_with_scroll(contact, wheel, frame, input, options, surface, None)
}

fn collect_with_scroll(
    contact: &mut Option<Contact>,
    wheel: &mut Option<WheelWitness>,
    frame: u64,
    input: &InputState,
    options: egui::InputOptions,
    surface: Surface,
    override_scroll: Option<f32>,
) -> Batch {

    let mut out = Batch::default();
    let previous_wheel = wheel.take();
    let Surface { rect, clip, cover, size, scale } = surface;
    let Some(hit) = TextureHitMap::new(rect, clip, size).filter(|_| {
        input.focused && !input.events.iter().any(|e| matches!(e, Event::WindowFocused(false)))
    }).map(|hit| hit.excluding(cover)) else {
        out.cancel(contact);
        out.tap = Some(false);
        return out;
    };
    // A repaint can retire the hit target without retiring the old physical
    // down. Keep that witness while processing this batch, even after cancel.
    let mut primary_held = contact.is_some_and(|c| c.source == ContactSource::Pointer);
    // Do not carry an old down through an unpainted frame or a changed
    // hit map, even when both recorded points still happen to be visible.
    // The drawer can repaint at a different native DPR without moving its
    // logical rectangle or changing its WebKit texture dimensions. That
    // also breaks the origin witness for a previous scroll smoothing tail.
    let native_scale = input.raw.viewports.get(&input.raw.viewport_id)
        .and_then(|viewport| viewport.native_pixels_per_point);
    if contact.as_mut().is_some_and(|c| !c.continues(hit, surface, frame, native_scale)) {
        out.cancel(contact);
    }
    let pixel = |pos| hit.page_pixel(pos);

    // Actual fresh wheel input can still conflict with a held contact
    // even if the final cursor is outside. Unowned momentum cannot.
    let mut raw_sample = input.events.iter().any(|event| matches!(event,
        Event::MouseWheel { phase: TouchPhase::Move, delta, source, .. }
            if *source != egui::MouseWheelSource::Momentum
                && delta.is_finite() && (delta.x != 0.0 || delta.y != 0.0)
    ));
    let point = input.pointer.latest_pos().and_then(|pos| pixel(pos).map(|p| (pos, p)));
    let near_contact = contact.is_some() || input.events.iter().any(|event| matches!(event,
        Event::PointerButton { button: PointerButton::Primary, pos, .. } if hit.contains(*pos)
    ));
    let prior_wheel = previous_wheel.filter(|w| {
        w.frame.checked_add(1) == Some(frame) && w.surface == surface && w.native_scale == native_scale
    });
    let mut routed_wheel = None;
    if let Some((position, p)) = point.filter(|_| scale.is_finite() && scale > 0.0) {
        let prior_pos = contact.map(|c| c.last_pos).or(prior_wheel.as_ref().map(|w| w.position));
        let continuous = prior_wheel.as_ref().is_some_and(|w| {
            w.position == position
                && input.events.iter().filter_map(pointer_sample).all(|p| p == Some(position))
        });
        // Admit only momentum attributable to the same continuously
        // painted trackpad stream. An old OS momentum event before a new
        // tap, or mixed with a fresh raw wheel, cannot be its origin or
        // inflate the new lane's smooth delta.
        let mut last_trackpad = prior_wheel.as_ref().filter(|_| continuous)
            .and_then(|w| w.last_trackpad)
            .filter(|at| (0.0..=0.15).contains(&(input.time - at)));
        // A first event for a replacement paint cannot create momentum
        // authority for another event in the very same batch.
        let mut momentum_authorized = last_trackpad.is_some();
        let mut raw_at = None;
        let mut wheel_events = Vec::new();
        for (index, event) in input.events.iter().enumerate() {
            if !is_wheel_edge(event) { continue; }
            let Event::MouseWheel { source, phase, delta, .. } = *event else { continue };
            let momentum = source == egui::MouseWheelSource::Momentum;
            if momentum && (!momentum_authorized || last_trackpad.is_none()) { continue; }
            let moving = delta.x != 0.0 || delta.y != 0.0;
            raw_at.get_or_insert(index);
            wheel_events.push(event.clone());
            raw_sample |= phase == TouchPhase::Move && moving;
            if phase == TouchPhase::Cancel || (momentum && phase == TouchPhase::End) {
                last_trackpad = None;
                momentum_authorized = false;
            } else if source == egui::MouseWheelSource::Trackpad || momentum {
                if source == egui::MouseWheelSource::Trackpad && phase == TouchPhase::Start {
                    momentum_authorized = false;
                }
                if (phase == TouchPhase::Start || (phase == TouchPhase::Move && moving))
                    && input.time.is_finite()
                {
                    last_trackpad = Some(input.time);
                }
            } else if moving {
                last_trackpad = None;
                momentum_authorized = false;
            }
        }
        let owns_wheel = raw_at.map_or(continuous, |at| {
            wheel_samples_stay_at(&input.events, at, position, prior_pos)
        });
        if owns_wheel {
            // The viewport-wide smooth delta may contain residual movement from a
            // previous surface or page even if this frame has a fresh raw tick.
            // Advance egui's wheel state only with this painted target's events.
            let mut state = if continuous {
                prior_wheel.unwrap().input
            } else {
                InputState::default()
            };
            state.time = input.time - f64::from(input.stable_dt);
            let raw = RawInput {
                screen_rect: Some(input.viewport_rect()),
                time: Some(input.time),
                predicted_dt: input.predicted_dt,
                events: wheel_events,
                ..Default::default()
            };
            state = state.begin_pass(raw, true, input.pixels_per_point(), options);
            let scroll = override_scroll.unwrap_or(state.smooth_scroll_delta.y);
            if scroll.is_finite() && scroll.abs() > 0.1 {
                routed_wheel = Some((p, hit.page_delta_y(-scroll).clamp(-400.0, 400.0)));
            }
            // Preserve the just-ended trackpad's exact provenance briefly for
            // an OS momentum continuation; this alone emits no scroll.
            if state.is_scrolling() || override_scroll.is_some() || last_trackpad.is_some() {
                *wheel = Some(WheelWitness { frame, surface, native_scale, position, input: state, last_trackpad });
            }
        }
    }
    if (raw_sample && (point.is_some() || near_contact)) || routed_wheel.is_some() {
        // A real wheel batch and a release cannot authorize different DOM
        // positions in one pass, including UP then PointerGone.
        out.cancel(contact);
        out.tap = Some(false);
        out.wheel = routed_wheel;
        return out;
    }
    let mut starts = 0;
    let mut trailing: Option<usize> = None;
    let mut events = input.events.as_slice();
    while let Some((event, rest)) = events.split_first() {
        events = rest;
        let Some(edge) = contact_edge(event, &mut events) else { continue };
        match edge {
            Edge::Down(source, pos) => {
                if source == ContactSource::Pointer && std::mem::replace(&mut primary_held, true) {
                    // Odin's Wayland seat can project wl_touch down while the
                    // mouse primary is down. Neither the second down nor a
                    // later anonymous up proves which source owns this press.
                    // Do not let them replace an owned capture or arm WebInput.
                    if contact.is_none_or(|c| c.source == ContactSource::Pointer) {
                        out.cancel(contact);
                        out.tap = Some(false);
                    }
                    continue;
                }
                if contact.is_some() || (matches!(source, ContactSource::Touch(..)) && primary_held) {
                    // A second *projected* primary down conflicts with any
                    // existing capture, including a mouse followed by a raw
                    // touch or a touch followed by a mouse. Do not replace
                    // one owner with the other, nor leave the first armed at
                    // its old coordinate. Unprojected secondary raw starts
                    // never reach this branch.
                    out.cancel(contact);
                    out.tap = Some(false);
                    trailing = None;
                    continue;
                }
                trailing = None;
                out.tap = Some(false);
                let Some(p) = pixel(pos) else { continue };
                if starts == MAX_STARTS {
                    break;
                }
                starts += 1;
                *contact = Some(Contact::capture(source, p, pos, surface, frame, native_scale));
                out.events.push(("down", p));
            }
            Edge::Move(source, pos) => {
                // wl_touch Down is preceded by PointerMoved in the native
                // stream. Its position must not drag the old page/control
                // before the duplicate down below can cancel the capture.
                if source == ContactSource::Pointer && primary_held
                    && matches!(events.first(), Some(Event::PointerButton {
                        button: PointerButton::Primary, pressed: true, pos: down, ..
                    }) if *down == pos)
                {
                    continue;
                }
                let Some(c) = contact.as_mut().filter(|c| c.source == source) else { continue };
                let Some(p) = pixel(pos) else {
                    out.cancel(contact);
                    continue;
                };
                c.last_pos = pos;
                if c.last == p {
                    continue;
                }
                c.last = p;
                // Preserve the first axis choice even if a swipe returns to
                // the origin. Coalesce the rest to the final sample.
                if let Some(i) = trailing {
                    out.events[i] = ("move", p);
                } else {
                    trailing = Some(out.events.len());
                    out.events.push(("move", p));
                }
                if !c.dragged && c.beyond_slop(p) {
                    c.dragged = true;
                    trailing = None;
                }
            }
            Edge::Up(source, pos) => {
                if source == ContactSource::Pointer {
                    primary_held = false;
                }
                let Some(c) = (*contact).filter(|c| c.source == source) else { continue };
                if let Some(p) = pixel(pos) {
                    *contact = None;
                    out.events.push(("up", p));
                    out.tap = Some(!c.dragged && !c.beyond_slop(p));
                } else {
                    out.cancel(contact);
                }
            }
            Edge::Cancel(source, projected) => {
                // The anonymous stream has no stronger identity than its
                // own Gone edge. Keep that cancellation, not a raw secondary
                // cancellation with no matching pointer projection.
                if contact.is_some_and(|c| c.source == source || (projected && c.source == ContactSource::Pointer)) {
                    out.cancel(contact);
                }
            }
            Edge::Gone => {
                // Odin sends PointerGone after a normal up, and before a
                // synthetic out-of-bounds release when the touch is cancelled.
                out.cancel(contact);
            }
        }
    }
    if contact.is_some_and(|c| c.source == ContactSource::Pointer) && !input.pointer.primary_down() {
        out.cancel(contact);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{Context, pos2, vec2};

    fn button(x: f32, y: f32, pressed: bool) -> Event {
        Event::PointerButton {
            pos: pos2(x, y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    #[derive(Default)]
    struct TestUi {
        ctx: Context,
        textures: FrameTextures,
    }

    impl TestUi {
        fn pass(&mut self, contact: &mut Option<Contact>, events: Vec<Event>) -> Batch {
            let rect = Rect::from_min_size(pos2(10., 10.), vec2(400., 320.));
            let clip = Rect::from_min_max(pos2(20., 20.), pos2(400., 320.));
            self.pass_at(contact, events, rect, clip, [401, 321], 1.)
        }

        fn pass_at(
            &mut self,
            contact: &mut Option<Contact>,
            events: Vec<Event>,
            rect: Rect,
            clip: Rect,
            size: [u32; 2],
            scale: f32,
        ) -> Batch {
            self.pass_surface(contact, events, Surface { rect, clip, cover: None, size, scale })
        }

        fn pass_surface(
            &mut self,
            contact: &mut Option<Contact>,
            events: Vec<Event>,
            surface: Surface,
        ) -> Batch {
            self.pass_surface_dpr(contact, events, surface, None)
        }

        fn pass_surface_dpr(
            &mut self,
            contact: &mut Option<Contact>,
            events: Vec<Event>,
            surface: Surface,
            native_scale: Option<f32>,
        ) -> Batch {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(900., 800.));
            let mut raw = RawInput {
                events,
                screen_rect: Some(screen),
                ..Default::default()
            };
            raw.viewports.entry(raw.viewport_id).or_default().native_pixels_per_point = native_scale;
            let mut batch = Batch::default();
            let mut frame_output = self.ctx.run_ui(raw, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                batch = ui.input(|i| collect(contact, &mut None, frame, i, Default::default(), surface));
            });
            self.textures.finish(&mut frame_output);
            batch
        }
    }

    #[test]
    fn scrolled_texture_maps_visible_rows_and_dropdown_edges_at_all_scales() {
        for scale in [1.0, 1.25, 1.5] {
            let mut fixture = TestUi::default();
            let mut contact = None;
            let rect = Rect::from_min_size(pos2(28., -35. * scale), vec2(400., 320.) * scale);
            let screen = |x, y| rect.min + vec2(x, y) * scale;
            let clip = Rect::from_min_max(screen(12., 76.), screen(388., 282.));
            for (pos, expected) in [
                (screen(300.25, 250.25), Some([300, 250])),
                (screen(299.75, 250.25), Some([299, 250])),
                (screen(300.25, 249.75), Some([300, 249])),
                (screen(14.25, 76.25), Some([14, 76])),
                (screen(14.25, 75.75), None), // beneath the sticky header
                (screen(388., 250.25), None), // non-visible right edge
                (screen(300.25, 282.), None), // non-visible bottom edge
            ] {
                let out = fixture.pass_at(
                    &mut contact,
                    vec![button(pos.x, pos.y, true), button(pos.x, pos.y, false), Event::PointerGone],
                    rect, clip, [400, 320], scale,
                );
                if let Some(pixel) = expected {
                    assert_eq!(out.events, [("down", pixel), ("up", pixel)], "scale={scale}");
                    assert_eq!(out.tap, Some(true));
                } else {
                    assert!(out.events.is_empty(), "scale={scale}");
                    assert_eq!(out.tap, Some(false));
                }
            }
        }
    }

    fn touch(device: u64, id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch { device_id: TouchDeviceId(device), id: TouchId(id), phase, pos, force: None }
    }

    fn projected_touch_start(device: u64, id: u64, pos: Pos2) -> Vec<Event> {
        vec![touch(device, id, TouchPhase::Start, pos),
            Event::PointerMoved(pos), button(pos.x, pos.y, true)]
    }

    fn projected_touch_end(device: u64, id: u64, actual: Pos2, cursor: Pos2) -> Vec<Event> {
        vec![touch(device, id, TouchPhase::End, actual),
            button(cursor.x, cursor.y, false), Event::PointerGone]
    }

    #[test]
    fn w52_decky_secondary_touch_and_mouse_cannot_finish_the_captured_finger() {
        let mut fixture = TestUi::default();
        let mut contact = None;
        let a = pos2(50., 50.);
        let b = pos2(180., 150.);
        assert_eq!(fixture.pass(&mut contact, projected_touch_start(1, 7, a)).events,
            [("down", [40, 40])]);

        // A different finger on the same device isn't projected; even a
        // matching numeric ID on a different device isn't the captured one.
        let other = fixture.pass(&mut contact, vec![
            touch(1, 8, TouchPhase::Start, b),
            touch(1, 8, TouchPhase::Cancel, b),
            touch(2, 7, TouchPhase::Cancel, b), Event::PointerGone,
            Event::PointerMoved(b), button(b.x, b.y, false),
        ]);
        assert!(other.events.is_empty());
        assert_eq!(other.tap, None);
        assert!(contact.is_some());

        let end = fixture.pass(&mut contact, projected_touch_end(1, 7, a, b));
        assert_eq!(end.events, [("up", [40, 40])]);
        assert_eq!(end.tap, Some(true));
        assert!(contact.is_none());
    }

    #[test]
    fn w52_decky_real_end_must_be_inside_the_current_clip() {
        let mut fixture = TestUi::default();
        let mut contact = None;
        let inside = pos2(50., 50.);
        let outside = pos2(15., 50.);
        let mut events = projected_touch_start(1, 7, inside);
        events.extend(projected_touch_end(1, 7, outside, inside));
        let out = fixture.pass(&mut contact, events);
        assert_eq!(out.events, [("down", [40, 40]), ("cancel", [40, 40])]);
        assert_eq!(out.tap, Some(false));
        assert!(contact.is_none());

        // A cancellation must also win against a later compatibility up,
        // but never require the next physical contact to pay for it.
        let mut events = projected_touch_start(1, 8, inside);
        events.push(touch(1, 8, TouchPhase::Cancel, inside));
        events.push(Event::PointerGone);
        events.extend(projected_touch_end(1, 8, inside, inside));
        events.extend(projected_touch_start(1, 9, inside));
        events.extend(projected_touch_end(1, 9, inside, inside));
        let out = fixture.pass(&mut contact, events);
        assert_eq!(out.events, [
            ("down", [40, 40]), ("cancel", [40, 40]), ("down", [40, 40]), ("up", [40, 40]),
        ]);
        assert_eq!(out.tap, Some(true));
    }

    #[test]
    fn w52_decky_old_finger_cannot_click_a_repainted_surface() {
        let mut fixture = TestUi::default();
        let mut contact = None;
        let rect = Rect::from_min_size(pos2(10., 10.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1. };
        let p = pos2(50., 50.);
        assert_eq!(fixture.pass_surface(&mut contact, projected_touch_start(1, 7, p), surface).events,
            [("down", [40, 40])]);
        let changed = Surface { clip: rect.shrink(4.), ..surface };
        let old = fixture.pass_surface(&mut contact, projected_touch_end(1, 7, p, p), changed);
        assert_eq!(old.events, [("cancel", [40, 40])]);
        assert_eq!(old.tap, Some(false));
        let mut events = projected_touch_start(1, 8, p);
        events.extend(projected_touch_end(1, 8, p, p));
        let next = fixture.pass_surface(&mut contact, events, changed);
        assert_eq!(next.events, [("down", [40, 40]), ("up", [40, 40])]);
        assert_eq!(next.tap, Some(true));
    }

    #[test]
    fn w52_decky_chord_overlap_cancels_the_press_even_if_the_page_repaints() {
        for clip_top in [20.0, 30.0] {
            let mut fixture = TestUi::default();
            let mut contact = None;
            let original = fixture.pass(&mut contact, vec![button(70.0, 70.0, true)]);
            assert_eq!(original.events, vec![("down", [60, 60])]);
            // Odin's native stream: the touch adds a second anonymous down
            // before the mouse's up. Its projected move already exceeds
            // slop, but must not drag the first control before cancellation.
            let overlap = fixture.pass_at(
                &mut contact,
                vec![
                    Event::PointerMoved(pos2(120.0, 70.0)),
                    button(120.0, 70.0, true),
                    button(120.0, 70.0, false),
                    Event::PointerGone,
                ],
                Rect::from_min_size(pos2(10.0, 10.0), vec2(400.0, 320.0)),
                Rect::from_min_max(pos2(20.0, clip_top), pos2(400.0, 320.0)),
                [401, 321],
                1.0,
            );
            assert_eq!(overlap.events, vec![("cancel", [60, 60])]);
            assert_eq!(overlap.tap, Some(false));
            assert!(contact.is_none());

            // The old plugin's host may have gone away; no isolated up can
            // create a click or keyboard gesture in the replacement Host.
            let mut replacement = None;
            let stale = fixture.pass(&mut replacement, vec![button(75.0, 75.0, false)]);
            assert!(stale.events.is_empty());
            assert_eq!(stale.tap, None);
            let fresh = fixture.pass(
                &mut replacement,
                vec![button(90.0, 90.0, true), button(90.0, 90.0, false)],
            );
            assert_eq!(fresh.events, vec![("down", [80, 80]), ("up", [80, 80])]);
            assert_eq!(fresh.tap, Some(true));
        }
    }

    #[test]
    fn w52_decky_unowned_scroll_tail_does_not_consume_a_fresh_tap() {
        let mut fixture = TestUi::default();
        let rect = Rect::from_min_size(pos2(10., 10.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect.shrink(10.), cover: None, size: [400, 320], scale: 1. };
        let inside = pos2(50., 50.);
        let outside = pos2(15., 50.);
        let mut contact = None;
        let mut wheel = None;
        let mut step = |frame, events, delta| {
            let mut out = Batch::default();
            let raw = RawInput { events, screen_rect: Some(rect.expand(30.)), ..Default::default() };
            let mut frame_output = fixture.ctx.run_ui(raw, |ui| {
                ui.ctx().input_mut(|i| i.smooth_scroll_delta = vec2(0.0, delta));
                out = ui.input(|i| collect_with_scroll(&mut contact, &mut wheel, frame, i, Default::default(), surface, Some(i.smooth_scroll_delta.y)));
            });
            fixture.textures.finish(&mut frame_output);
            out
        };
        assert!(step(1, vec![Event::PointerMoved(outside), wheel_event(16.)], 16.).wheel.is_none());
        let mut events = projected_touch_start(1, 1, inside);
        events.extend(projected_touch_end(1, 1, inside, inside));
        let tap = step(2, events, 8.);
        assert_eq!(tap.events, [("down", [40, 40]), ("up", [40, 40])]);
        assert_eq!(tap.tap, Some(true));
        assert!(tap.wheel.is_none());
    }

    fn wheel_event(delta: f32) -> Event {
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, delta),
            phase: TouchPhase::Move,
            source: egui::MouseWheelSource::Trackpad,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn wheel_tail_needs_continuous_same_paint_and_notice_cancels_existing_capture() {
        let mut fixture = TestUi::default();
        let rect = Rect::from_min_size(pos2(40., 30.), vec2(440., 350.));
        let surface = Surface { rect, clip: rect.shrink(4.), cover: None, size: [440, 350], scale: 1.0 };
        let pos = rect.center();
        let mut contact = None;
        let mut wheel = None;
        let mut step = |frame, surface, events, delta| {
            let mut out = Batch::default();
            let raw = RawInput { events, screen_rect: Some(rect.expand(30.0)), ..Default::default() };
            let mut frame_output = fixture.ctx.run_ui(raw, |ui| {
                ui.ctx().input_mut(|i| i.smooth_scroll_delta = vec2(0.0, delta));
                out = ui.input(|i| collect_with_scroll(&mut contact, &mut wheel, frame, i, Default::default(), surface, Some(i.smooth_scroll_delta.y)));
            });
            fixture.textures.finish(&mut frame_output);
            out
        };
        assert!(step(1, surface, vec![Event::PointerMoved(pos), wheel_event(10.)], 10.).wheel.is_some());
        assert!(step(2, surface, vec![], 6.).wheel.is_some());
        assert!(step(4, surface, vec![], 4.).wheel.is_none()); // invisible frame 3
        assert!(step(5, surface, vec![wheel_event(8.)], 8.).wheel.is_some());
        let mut covered_elsewhere = surface;
        covered_elsewhere.cover = Some(Rect::from_min_max(rect.min, pos - vec2(8., 8.)));
        assert!(step(6, covered_elsewhere, vec![], 4.).wheel.is_none()); // paint changed
        let down = step(7, surface, vec![button(pos.x, pos.y, true)], 0.);
        assert_eq!(down.events, [("down", [220, 175])]);
        let mut covered_here = surface;
        covered_here.cover = Some(Rect::from_center_size(pos, vec2(60., 30.)));
        assert_eq!(step(8, covered_here, vec![], 0.).events, [("cancel", [220, 175])]);
        assert!(step(9, surface, vec![button(pos.x, pos.y, false)], 0.).events.is_empty());
        assert!(step(10, covered_here, vec![wheel_event(10.)], 10.).wheel.is_none());
        let tap = step(11, surface, vec![button(pos.x, pos.y, true), button(pos.x, pos.y, false)], 0.);
        assert_eq!(tap.tap, Some(true));
    }


    #[test]
    fn m43r_native_dpr_retires_wheel_tail_without_eating_the_fresh_touch() {
        for (old_dpr, new_dpr) in [(1., 1.25), (1.25, 1.42), (1.42, 1.5), (1.5, 1.)] {
            let mut fixture = TestUi::default();
            let rect = Rect::from_min_size(pos2(28., 44.), vec2(500., 400.));
            let surface = Surface {
                rect, clip: rect.shrink(10.), cover: None, size: [400, 320], scale: 1.25,
            };
            let p = rect.min + vec2(300.25, 250.25) * surface.scale;
            let edge = pos2(surface.clip.right(), p.y);
            let mut contact = None;
            let mut wheel = None;
            let mut step = |dpr, events, delta| {
                let mut out = Batch::default();
                let mut raw = RawInput {
                    events,
                    screen_rect: Some(rect.expand(30.)),
                    ..Default::default()
                };
                raw.viewports.entry(raw.viewport_id).or_default().native_pixels_per_point = Some(dpr);
                let mut frame_output = fixture.ctx.run_ui(raw, |ui| {
                    let frame = ui.ctx().cumulative_frame_nr();
                    ui.ctx().input_mut(|i| i.smooth_scroll_delta = vec2(0., delta));
                    out = ui.input(|i| collect_with_scroll(&mut contact, &mut wheel, frame, i, Default::default(), surface, Some(i.smooth_scroll_delta.y)));
                });
                fixture.textures.finish(&mut frame_output);
                out
            };
            let seed = step(old_dpr, vec![Event::PointerMoved(p), wheel_event(15.)], 15.);
            assert_eq!(seed.wheel, Some(([300, 250], -12.)));
            assert_eq!(step(old_dpr, vec![], 10.).wheel, Some(([300, 250], -8.)));

            // A native DPR change need not move the logical rectangle, clip
            // or pointer. This old smoothing sample cannot own the new down.
            let first = step(new_dpr, projected_touch_start(1, 7, p), 5.);
            assert_eq!(first.wheel, None, "DPR {old_dpr}->{new_dpr}");
            assert_eq!(first.events, [("down", [300, 250])]);
            assert_eq!(first.tap, Some(false));

            // An unprojected second finger cannot claim that press. The first
            // moving to the exclusive clip edge cancels it, even if its
            // projected release cursor is still over the original button.
            let retired = step(new_dpr, vec![
                touch(1, 8, TouchPhase::Start, p),
                touch(1, 8, TouchPhase::End, p),
                touch(1, 7, TouchPhase::Move, edge),
                Event::PointerMoved(edge),
            ], 3.);
            assert_eq!(retired.events, [("cancel", [300, 250])]);
            assert_eq!(retired.tap, Some(false));
            assert!(step(new_dpr, projected_touch_end(1, 7, edge, p), 2.).events.is_empty());

            let next = step(new_dpr, projected_touch_start(1, 9, p), 1.);
            assert_eq!(next.events, [("down", [300, 250])]);
            assert!(next.wheel.is_none());
            let next = step(new_dpr, projected_touch_end(1, 9, p, p), 0.5);
            assert_eq!(next.events, [("up", [300, 250])]);
            assert_eq!(next.tap, Some(true));

            let live = step(new_dpr, vec![Event::PointerMoved(p), wheel_event(15.)], 15.);
            assert_eq!(live.wheel, Some(([300, 250], -12.)));
        }
    }

    #[test]
    fn wheel_batch_does_not_follow_a_later_pointer_into_another_column() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let mut fixture = TestUi::default();
            let rect = Rect::from_min_size(pos2(28., 44.), vec2(320., 380.) * scale);
            let to_panel = |x, y| rect.min + vec2(x, y) * scale;
            let surface = Surface {
                rect,
                clip: rect.shrink(8. * scale),
                cover: None,
                size: [320, 380],
                scale,
            };
            let a = to_panel(60.25, 240.25);
            let b = to_panel(241.25, 240.25);
            let outside = to_panel(4.25, 240.25);
            let mut contact = None;
            let mut wheel = None;
            let mut step = |frame, events, delta| {
                let mut out = Batch::default();
                let raw = RawInput { events, screen_rect: Some(rect.expand(30.)), ..Default::default() };
                let mut frame_output = fixture.ctx.run_ui(raw, |ui| {
                    ui.ctx().input_mut(|i| i.smooth_scroll_delta = vec2(0., delta * scale));
                    out = ui.input(|i| collect_with_scroll(&mut contact, &mut wheel, frame, i, Default::default(), surface, Some(i.smooth_scroll_delta.y)));
                });
                fixture.textures.finish(&mut frame_output);
                out
            };

            // This point was under the clipped native margin when the raw
            // sample arrived; a later move over the texture cannot adopt it.
            let entry = step(1, vec![Event::PointerMoved(outside), wheel_event(12.),
                Event::PointerMoved(b)], 12.);
            assert!(entry.wheel.is_none(), "scale={scale}");
            assert_eq!(entry.tap, Some(false));

            // Moving from a valid left column after sampling does not scroll
            // the right column; mixed samples also cannot be routed as one.
            assert!(step(2, vec![Event::PointerMoved(a), wheel_event(12.),
                Event::PointerMoved(b)], 12.).wheel.is_none());
            assert!(step(3, vec![Event::PointerMoved(a), wheel_event(12.),
                Event::PointerMoved(b), wheel_event(12.)], 24.).wheel.is_none());
            assert!(step(4, vec![], 6.).wheel.is_none());

            // A fresh sample with the same point before and after, followed
            // by the normal same-view smoothing tail, remains usable.
            let good = step(5, vec![Event::PointerMoved(b), wheel_event(12.),
                Event::PointerMoved(b)], 12.);
            let (p,delta)=good.wheel.unwrap();
            assert_eq!(p,[241,240]);
            assert!((delta+12.).abs()<0.001);
            let (p,delta)=step(6,vec![],6.).wheel.unwrap();
            assert_eq!(p,[241,240]);
            assert!((delta+6.).abs()<0.001);

            // A raw horizontal sample can become vertical through egui's
            // ALT modifier. If it arrived in the left column, none of the
            // coalesced smooth Y amount may adopt the later right column.
            let mut alt_x=wheel_event(0.);
            if let Event::MouseWheel { delta,modifiers,.. }=&mut alt_x {
                *delta=vec2(12.,0.);
                modifiers.alt=true;
            }
            let mixed=step(7,vec![Event::PointerMoved(a),alt_x.clone(),
                Event::PointerMoved(b),wheel_event(12.)],24.);
            assert!(mixed.wheel.is_none(),"scale={scale}");
            assert_eq!(mixed.tap,Some(false));
            // The same horizontal origin transformed to vertical is legal
            // when it stayed at the current actual painted target.
            let (p,delta)=step(8,vec![Event::PointerMoved(b),alt_x],12.).wheel.unwrap();
            assert_eq!(p,[241,240]);
            assert!((delta+12.).abs()<0.001);
        }
    }

    #[test]
    fn wheel_retires_a_held_release_and_cannot_arm_tap_at_any_drawer_scale() {
        for scale in [1.0, 1.25, 1.5, 1.42] {
            for (width, height) in [(476.0, 520.0), (546.0, 380.0)] {
                let mut fixture = TestUi::default();
                let mut contact = None;
                let rect = Rect::from_min_size(pos2(28., 44.), vec2(width, height) * scale);
                let clip = rect.shrink(10. * scale);
                let pos = rect.center();
                let size = [400, 320];
                let target = TextureHitMap::new(rect, clip, size).unwrap().page_pixel(pos).unwrap();
                assert_eq!(fixture.pass_at(&mut contact, vec![button(pos.x, pos.y, true)], rect, clip, size, scale).events,
                    [("down", target)]);
                let mut out = Batch::default();
                let raw = RawInput {
                    events: vec![wheel_event(14.0 * scale), button(pos.x, pos.y, false)],
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 1000.))),
                    ..Default::default()
                };
                let surface = Surface { rect, clip, cover: None, size, scale };
                let mut frame_output = fixture.ctx.run_ui(raw, |ui| {
                    ui.ctx().input_mut(|i| i.smooth_scroll_delta = vec2(0., 14. * scale));
                    let frame = ui.ctx().cumulative_frame_nr();
                    out = ui.input(|i| collect_with_scroll(&mut contact, &mut None, frame, i, Default::default(), surface, Some(i.smooth_scroll_delta.y)));
                });
                fixture.textures.finish(&mut frame_output);
                assert_eq!(out.events, [("cancel", target)]);
                assert_eq!(out.tap, Some(false));
                let (point, delta) = out.wheel.unwrap();
                assert_eq!(point, target);
                let moved_css = 14.0 * scale * size[1] as f32 / rect.height();
                assert!((delta + moved_css).abs() < 0.001);

                // End the synthetic wheel stream before the fresh press;
                // egui intentionally retains smoothing on a wheel Move.
                let mut end = wheel_event(0.0);
                if let Event::MouseWheel { phase, .. } = &mut end {
                    *phase = TouchPhase::End;
                }
                let fresh = fixture.pass_at(&mut contact,
                    vec![end, button(pos.x, pos.y, true), button(pos.x, pos.y, false)], rect, clip, size, scale);
                assert_eq!(fresh.events, [("down", target), ("up", target)]);
                assert_eq!(fresh.tap, Some(true));
            }
        }
    }

    #[test]
    fn fitted_drawer_resize_and_overlay_cannot_transfer_a_held_button() {
        use super::super::super::renderer::presentation::{DrawerEdges, fit_in_drawer};

        let mut fixture = TestUi::default();
        let mut contact = None;
        let surface = |height, scale| {
            let clip = Rect::from_min_size(pos2(20., 20.), vec2(400., height));
            let rect = fit_in_drawer(clip, clip.top(), [400, 320], scale, DrawerEdges::Flush);
            Surface { rect, clip, size: [400, 320], scale, cover: None }
        };
        let wide = surface(320., 1.);
        let short = surface(160., 1.5);
        let x = 270.25;
        let y = 100.25;
        let down = || button(x, y, true);
        let up = || button(x, y, false);
        let press = fixture.pass_surface(&mut contact, vec![down()], wide);
        assert_eq!(press.events, [("down", [250, 80])]);
        let stale = fixture.pass_surface(&mut contact, vec![up()], short);
        assert_eq!(stale.events, [("cancel", [250, 80])]);
        assert_eq!(stale.tap, Some(false));

        // Same physical position is over a different CSS button now. Only a
        // fresh pair may activate it. The pill neither stretches nor shifts it.
        let fresh = fixture.pass_surface(&mut contact, vec![down(), up()], short);
        assert_eq!(fresh.events, [("down", [300, 160]), ("up", [300, 160])]);
        assert_eq!(fresh.tap, Some(true));
        let covered = Surface {
            cover: Some(Rect::from_center_size(pos2(x, y), vec2(40., 20.))), ..short
        };
        assert_eq!(fixture.pass_surface(&mut contact, vec![down()], short).events, [("down", [300, 160])]);
        let blocked = fixture.pass_surface(&mut contact, vec![up()], covered);
        assert_eq!(blocked.events, [("cancel", [300, 160])]);
        assert_eq!(blocked.tap, Some(false));
        assert!(fixture.pass_surface(&mut contact, vec![down(), up()], covered).events.is_empty());

        // Collapsed drawer: no invisible CSS target; reopening alone is not a press.
        let collapsed = surface(0., 1.5);
        assert!(fixture.pass_surface(&mut contact, vec![down()], collapsed).events.is_empty());
        assert!(fixture.pass_surface(&mut contact, vec![up()], short).events.is_empty());
    }

    #[test]
    fn held_release_needs_continuous_identical_paint_even_within_the_new_clip() {
        let rect = Rect::from_min_size(pos2(40., 30.), vec2(440., 350.));
        let pos = rect.center();
        let press = |pressed| button(pos.x, pos.y, pressed);
        for scale in [1.0, 1.25, 1.5, 1.42] {
            let surface = Surface { rect, clip: rect, cover: None, size: [440, 350], scale };
            for change in [
                None,
                Some(Surface { clip: rect.shrink(4.), ..surface }),
                Some(Surface { cover: Some(Rect::from_min_size(rect.min, vec2(30., 25.))), ..surface }),
                Some(Surface { scale: scale + 0.25, ..surface }),
                Some(Surface { rect: rect.translate(vec2(1., 0.)), ..surface }),
                Some(Surface { size: [441, 350], ..surface }),
            ] {
                let mut fixture = TestUi::default();
                let mut contact = None;
                let down = fixture.pass_surface(&mut contact, vec![press(true)], surface);
                assert_eq!(down.events, [("down", [220, 175])]);
                assert!(fixture.pass_surface(&mut contact, vec![], surface).events.is_empty());
                if change.is_none() {
                    // egui rendered another route without painting this surface.
                    let mut frame_output = fixture.ctx.run_ui(RawInput::default(), |_| {});
                    fixture.textures.finish(&mut frame_output);
                }
                let current = change.unwrap_or(surface);
                let cancelled = fixture.pass_surface(&mut contact, vec![press(false)], current);
                assert_eq!(cancelled.events, [("cancel", [220, 175])]);
                assert_eq!(cancelled.tap, Some(false));
                assert!(contact.is_none());

                // A new contact on the current surface survives consecutive
                // frames and uses that surface's hit map, not the old one.
                let now = TextureHitMap::new(current.rect, current.clip, current.size)
                    .unwrap().excluding(current.cover).page_pixel(pos).unwrap();
                let fresh = fixture.pass_surface(&mut contact, vec![press(true)], current);
                assert_eq!(fresh.events, [("down", now)]);
                let fresh = fixture.pass_surface(&mut contact, vec![press(false)], current);
                assert_eq!(fresh.events, [("up", now)]);
                assert_eq!(fresh.tap, Some(true));
            }
        }
    }

    #[test]
    fn m42k_decky_native_dpr_retires_the_old_contact_with_unchanged_logical_surface() {
        let rect = Rect::from_min_size(pos2(10., 10.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1. };
        let p = pos2(50., 50.);
        // Both the native Wayland pointer-only projection and an explicit
        // touch ID must drop their old Up, then accept a distinct fresh pair.
        for tagged in [false, true] {
            for (old, new) in [(1., 1.25), (1.25, 1.42), (1.42, 1.5), (1.5, 1.)] {
                let mut fixture = TestUi::default();
                let mut contact = None;
                let down = |id| if tagged {
                    projected_touch_start(1, id, p)
                } else {
                    vec![Event::PointerMoved(p), button(p.x, p.y, true)]
                };
                let up = |id| if tagged {
                    projected_touch_end(1, id, p, p)
                } else {
                    vec![button(p.x, p.y, false), Event::PointerGone]
                };
                for change in [false, true] {
                    assert_eq!(fixture.pass_surface_dpr(&mut contact, down(7), surface, Some(old)).events,
                        [("down", [40, 40])]);
                    let released = fixture.pass_surface_dpr(
                        &mut contact, up(7), surface, Some(if change { new } else { old }),
                    );
                    let kind = if change { "cancel" } else { "up" };
                    assert_eq!(released.events, [(kind, [40, 40])], "tagged={tagged} DPR={old}->{new}");
                    assert_eq!(released.tap, Some(!change));
                    assert!(contact.is_none());
                    assert!(fixture.pass_surface_dpr(&mut contact, up(7), surface, Some(new)).events.is_empty());

                    let mut fresh = down(8);
                    fresh.extend(up(8));
                    let next = fixture.pass_surface_dpr(&mut contact, fresh, surface, Some(new));
                    assert_eq!(next.events, [("down", [40, 40]), ("up", [40, 40])]);
                    assert_eq!(next.tap, Some(true));
                }
            }
        }
    }

    #[test]
    fn clipping_a_stationary_or_subpixel_moved_finger_cannot_rearm_it() {
        for scale in [1.0, 1.25, 1.5] {
            let mut fixture = TestUi::default();
            let mut contact = None;
            let rect = Rect::from_min_size(pos2(28., 44.), vec2(400., 320.) * scale);
            let screen = |x, y| rect.min + vec2(x, y) * scale;
            let clip = Rect::from_min_max(screen(12., 76.), screen(388., 282.));
            let start = screen(308.25, 250.25);
            let moved = screen(308.75, 250.25);
            let drag_to = screen(330.25, 250.25);
            let mut clipped = clip;
            clipped.max.x = screen(308.5, 250.25).x;
            let mut run = |clip, events| fixture.pass_at(&mut contact, events, rect, clip, [400, 320], scale);
            assert_eq!(run(clip, vec![button(start.x, start.y, true)]).events, [("down", [308, 250])]);
            // The last native coordinate changed even though it quantized to
            // the same CSS pixel. The next clip excludes only that last point.
            assert!(run(clip, vec![Event::PointerMoved(moved)]).events.is_empty());
            let canceled = run(clipped, vec![]);
            assert_eq!(canceled.events, [("cancel", [308, 250])], "scale={scale}");
            assert_eq!(canceled.tap, Some(false));
            assert!(run(clip, vec![button(start.x, start.y, false)]).events.is_empty());

            // A fresh horizontal slider stroke remains a drag, not a tap.
            let drag = run(
                clip,
                vec![button(start.x, start.y, true), Event::PointerMoved(drag_to), button(drag_to.x, drag_to.y, false)],
            );
            assert_eq!(drag.events, [("down", [308, 250]), ("move", [330, 250]), ("up", [330, 250])]);
            assert_eq!(drag.tap, Some(false));
        }
    }

    #[test]
    fn same_frame_swipe_keeps_its_origin_axis_and_last_move_even_when_returning_to_start() {
        let mut events = vec![
            button(50., 50., true),
            Event::PointerMoved(pos2(50., 58.)),
            Event::PointerMoved(pos2(50., 59.)),
        ];
        events.extend((0..2000).map(|i| Event::PointerMoved(pos2(100. + (i % 100) as f32, 60.))));
        events.extend([
            Event::PointerMoved(pos2(51., 51.)),
            button(50., 50., false),
            Event::PointerGone,
        ]);
        let out = TestUi::default().pass(&mut None, events);
        assert_eq!(
            out.events,
            [("down", [40, 40]), ("move", [40, 49]), ("move", [41, 41]), ("up", [40, 40])]
        );
        assert_eq!(out.tap, Some(false));
    }

    #[test]
    fn a_finger_that_starts_outside_the_clip_or_leaves_it_cannot_click_inside() {
        let mut fixture = TestUi::default();
        let mut contact = None;
        let out = fixture.pass(
            &mut contact,
            vec![
                button(15., 50., true),
                Event::PointerMoved(pos2(50., 50.)),
                button(50., 50., false),
            ],
        );
        assert!(out.events.is_empty());
        assert_eq!(out.tap, Some(false));
        let out = fixture.pass(
            &mut contact,
            vec![
                button(50., 50., true),
                Event::PointerMoved(pos2(15., 50.)),
                button(50., 50., false),
            ],
        );
        assert_eq!(out.events, [("down", [40, 40]), ("cancel", [40, 40])]);
        assert_eq!(out.tap, Some(false));
        assert!(contact.is_none());
    }

    #[test]
    fn release_and_cross_frame_motion_can_each_disqualify_a_tap() {
        let mut fixture = TestUi::default();
        let mut contact = None;
        let tap = fixture.pass(
            &mut contact,
            vec![button(30., 30., true), button(38., 30., false), Event::PointerGone],
        );
        assert_eq!(tap.tap, Some(true));
        let swipe = fixture.pass(&mut contact, vec![button(30., 30., true), button(39., 30., false)]);
        assert_eq!(swipe.events, [("down", [20, 20]), ("up", [29, 20])]);
        assert_eq!(swipe.tap, Some(false));
        fixture.pass(&mut contact, vec![button(50., 50., true)]);
        let drag = fixture.pass(&mut contact, vec![Event::PointerMoved(pos2(150., 150.))]);
        assert_eq!(drag.events, [("move", [140, 140])]);
        let up = fixture.pass(&mut contact, vec![button(50., 50., false), Event::PointerGone]);
        assert_eq!(up.tap, Some(false));
    }

    #[test]
    fn focus_loss_and_odin_touch_cancel_revoke_the_capture_once() {
        for cancel in [
            vec![
                Event::WindowFocused(false),
                Event::WindowFocused(true),
                button(50., 50., false),
            ],
            vec![Event::PointerGone, button(-100., -100., false), Event::PointerGone],
        ] {
            let mut fixture = TestUi::default();
            let mut contact = None;
            fixture.pass(&mut contact, vec![button(50., 50., true)]);
            let out = fixture.pass(&mut contact, cancel);
            assert_eq!(out.events, [("cancel", [40, 40])]);
            assert_eq!(out.tap, Some(false));
            assert!(fixture.pass(&mut contact, vec![button(50., 50., false)]).events.is_empty());
        }
    }

    #[test]
    fn cancelling_after_a_drag_preserves_the_last_valid_move() {
        let out = TestUi::default().pass(
            &mut None,
            vec![
                button(50., 50., true),
                Event::PointerMoved(pos2(50., 66.)),
                Event::PointerMoved(pos2(50., 110.)),
                Event::PointerMoved(pos2(50., 125.)),
                button(50., 350., false),
            ],
        );
        assert_eq!(
            out.events,
            [
                ("down", [40, 40]),
                ("move", [40, 56]),
                ("move", [40, 115]),
                ("cancel", [40, 115])
            ]
        );
        assert_eq!(out.tap, Some(false));
    }

    #[test]
    fn queued_taps_keep_distinct_endpoints_and_a_burst_cannot_flood_the_host() {
        let events = (30..130)
            .flat_map(|x| [button(x as f32, 40., true), button(x as f32, 40., false)])
            .collect();
        let mut contact = None;
        let out = TestUi::default().pass(&mut contact, events);
        assert_eq!(out.events.len(), 2 * MAX_STARTS);
        assert_eq!(
            &out.events[..4],
            &[("down", [20, 30]), ("up", [20, 30]), ("down", [21, 30]), ("up", [21, 30])]
        );
        assert_eq!(out.tap, Some(false));
        assert!(contact.is_none());
    }

    /// Real egui scrolling: no fixture writes to smooth_scroll_delta.
    fn m44i_wheel_frame(
        ui: &mut TestUi,
        contact: &mut Option<Contact>,
        wheel: &mut Option<WheelWitness>,
        time: f64,
        screen: Rect,
        surface: Option<Surface>,
        events: Vec<Event>,
    ) -> Batch {
        let mut batch = Batch::default();
        let raw = RawInput {
            events,
            time: Some(time),
            screen_rect: Some(screen),
            ..Default::default()
        };
        let options = ui.ctx.options(|o| o.input_options);
        let mut full = ui.ctx.run_ui(raw, |ui| {
            if let Some(surface) = surface {
                let frame = ui.ctx().cumulative_frame_nr();
                batch = ui.input(|input| collect(contact, wheel, frame, input, options, surface));
            }
        });
        ui.textures.finish(&mut full);
        batch
    }

    #[test]
    fn m44i_first_new_wheel_sample_does_not_inherit_old_surface_remainder() {
        let landscape = Rect::from_min_size(Pos2::ZERO, vec2(640., 440.));
        let portrait = Rect::from_min_size(Pos2::ZERO, vec2(440., 640.));
        let old_rect = Rect::from_min_size(pos2(20., 30.), vec2(540., 340.));
        let new_rect = Rect::from_min_size(pos2(31., 43.), vec2(320., 496.));
        let old = Surface { rect: old_rect, clip: old_rect.shrink(8.), cover: None, size: [540, 340], scale: 1. };
        let new = Surface { rect: new_rect, clip: new_rect.shrink(8.), cover: None, size: [400, 496], scale: 1.42 };
        let p = pos2(111.2, 143.25);
        for reenter in [false, true] {
            let (mut old_ui, mut clean_ui) = (TestUi::default(), TestUi::default());
            let (mut old_contact, mut clean_contact) = (None, None);
            let (mut old_wheel, mut clean_wheel) = (None, None);
            let old_events = vec![Event::PointerMoved(p), wheel_event(80.)];
            let clean_events = vec![Event::PointerMoved(p)];
            let seed = m44i_wheel_frame(&mut old_ui, &mut old_contact, &mut old_wheel,
                1., landscape, Some(old), old_events);
            assert!(seed.wheel.is_some());
            m44i_wheel_frame(&mut clean_ui, &mut clean_contact, &mut clean_wheel,
                1., landscape, Some(old), clean_events);
            if reenter {
                // Host::retire_touch drops both witnesses on subview exit.
                old_contact = None;
                old_wheel = None;
                m44i_wheel_frame(&mut old_ui, &mut old_contact, &mut old_wheel,
                    1.016, portrait, None, vec![]);
                m44i_wheel_frame(&mut clean_ui, &mut clean_contact, &mut clean_wheel,
                    1.016, portrait, None, vec![]);
            }
            let fresh = vec![Event::PointerMoved(p), wheel_event(4.)];
            let a = m44i_wheel_frame(&mut old_ui, &mut old_contact, &mut old_wheel,
                1.032, portrait, Some(new), fresh.clone());
            let b = m44i_wheel_frame(&mut clean_ui, &mut clean_contact, &mut clean_wheel,
                1.032, portrait, Some(new), fresh);
            let (a_pixel, a_delta) = a.wheel.expect("a genuine sample still scrolls the new page");
            let (clean_pixel, clean_delta) = b.wheel.expect("fresh sample on a clean stream");
            assert_eq!(clean_pixel, [100, 100]);
            assert_eq!(a_pixel, clean_pixel);
            assert!((clean_delta + 4.).abs() < 0.001, "clean replay delta {clean_delta}");
            assert!((a_delta - clean_delta).abs() < 0.001,
                "reenter={reenter}: a new page received old scroll remainder: {a_delta} vs {clean_delta}");
        }
    }


    #[test]
    fn m44i_zero_start_enables_live_trackpad_scroll_only_until_end() {
        let mut ui = TestUi::default();
        ui.ctx.options_mut(|options| options.input_options.line_scroll_speed = 23.);
        let rect = Rect::from_min_size(pos2(20., 20.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1. };
        let mut contact = None;
        let mut wheel = None;
        let p = pos2(100.2, 150.2);
        let phase = |phase, lines| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0., lines),
            phase,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Trackpad,
        };
        let mut frame = |time, events| {
            m44i_wheel_frame(&mut ui, &mut contact, &mut wheel, time, rect, Some(surface), events)
        };
        assert!(frame(1., vec![Event::PointerMoved(p), phase(TouchPhase::Start, 0.)]).wheel.is_none());
        let live = frame(1.016, vec![phase(TouchPhase::Move, 2.)]);
        assert_eq!(live.wheel, Some(([80, 130], -46.)));
        assert!(frame(1.032, vec![phase(TouchPhase::End, 0.)]).wheel.is_none());
        assert!(frame(1.048, vec![]).wheel.is_none());
        let fresh = frame(1.064, vec![phase(TouchPhase::Move, 2.)]);
        let (pixel, delta) = fresh.wheel.expect("discrete wheel still works after End");
        assert_eq!(pixel, [80, 130]);
        assert!(delta < 0. && delta > -46.);
    }

    #[test]
    fn m44i_rotating_a_drag_ends_at_its_old_page_coordinate_and_fresh_touch_remaps() {
        use super::super::super::renderer::presentation::{DrawerEdges, fit_in_drawer};

        let landscape = Rect::from_min_size(Pos2::ZERO, vec2(720., 450.));
        let portrait = Rect::from_min_size(Pos2::ZERO, vec2(450., 720.));
        let fit = |screen: Rect, size: [u32; 2], scale| {
            let clip = screen.shrink(20.);
            let rect = fit_in_drawer(clip, clip.top(), size.map(|n| n as usize), scale, DrawerEdges::Flush);
            Surface { rect, clip, cover: None, size, scale }
        };
        let wide = fit(landscape, [680, 410], 1.);
        let tall = fit(portrait, [328, 544], 1.42);
        let p = pos2(107.25, 120.25);
        let q = pos2(148.25, 175.25);
        let mut ui = TestUi::default();
        let mut contact = None;
        let mut wheel = None;
        let mut frame = |time, screen, surface, events| {
            m44i_wheel_frame(&mut ui, &mut contact, &mut wheel, time, screen, surface, events)
        };
        let start = frame(1., landscape, Some(wide), projected_touch_start(1, 1, p));
        assert_eq!(start.events, [("down", [87, 100])]);
        let motion = frame(1.016, landscape, Some(wide),
            vec![touch(1, 1, TouchPhase::Move, q), Event::PointerMoved(q)]);
        assert_eq!(motion.events, [("move", [128, 155])]);
        let mut stale = vec![touch(1, 1, TouchPhase::Move, q), Event::PointerMoved(q)];
        stale.extend(projected_touch_end(1, 1, q, q));
        let rotated = frame(1.032, portrait, Some(tall), stale);
        assert_eq!(rotated.events, [("cancel", [128, 155])]);
        assert_eq!(rotated.tap, Some(false));
        frame(1.048, portrait, None, vec![]);
        let late = frame(1.064, portrait, Some(tall), projected_touch_end(1, 1, q, q));
        assert!(late.events.is_empty());
        assert!(!late.tap.unwrap_or(false));
        let mut fresh = projected_touch_start(1, 2, q);
        fresh.extend(projected_touch_end(1, 2, q, q));
        let accepted = frame(1.080, portrait, Some(tall), fresh);
        assert_eq!(accepted.events, [("down", [102, 124]), ("up", [102, 124])]);
        assert_eq!(accepted.tap, Some(true));
    }



    #[test]
    fn m54d_retired_momentum_never_scrolls_or_steals_a_fresh_plugin_tap() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 480.));
        for scale in [1.0, 1.42, 1.5] {
            let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 260.) * scale);
            let p = rect.min + vec2(100., 110.) * scale;
            let old = Surface { rect, clip: rect, cover: None, size: [400, 260], scale };
            // The new plugin can have the very same hit point and physical
            // rectangle even though its painted scope/cover has changed.
            let next = Surface { cover: Some(Rect::from_min_size(rect.min, vec2(30., 40.))), ..old };
            let momentum = |delta| Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point, delta: vec2(0.,delta), phase: TouchPhase::Move,
                modifiers: egui::Modifiers::NONE, source: egui::MouseWheelSource::Momentum,
            };
            let mut ui = TestUi::default();
            let mut contact = None;
            let mut wheel = None;
            let mut frame = |time, surface, events| {
                m44i_wheel_frame(&mut ui, &mut contact, &mut wheel, time, screen, surface, events)
            };
            assert!(frame(1., Some(old), vec![Event::PointerMoved(p), wheel_event(48.)]).wheel.is_some());
            let live = frame(1.016, Some(old), vec![momentum(12.)]);
            assert!(live.wheel.is_some(), "the actual continuously owned momentum stays usable");
            let retired = frame(1.032, Some(next), vec![momentum(12.)]);
            assert!(retired.wheel.is_none(), "old raw momentum must not mint a new plugin wheel owner");
            assert_ne!(retired.tap, Some(false), "unattributed momentum is not a new gesture");
            let mut tap = vec![momentum(9.)];
            tap.extend(projected_touch_start(1, 7, p));
            tap.extend(projected_touch_end(1, 7, p, p));
            let accepted = frame(1.048, Some(next), tap);
            let pixel = TextureHitMap::new(next.rect,next.clip,next.size).unwrap().page_pixel(p).unwrap();
            assert_eq!(accepted.events, [("down", pixel), ("up", pixel)]);
            assert_eq!(accepted.tap, Some(true));
            assert!(accepted.wheel.is_none());
            // After the new real wheel starts, its own momentum may continue,
            // but not after an unpainted frame/focus transition.
            assert!(frame(1.064, Some(next), vec![Event::PointerMoved(p), wheel_event(20.)]).wheel.is_some());
            assert!(frame(1.080, Some(next), vec![momentum(6.)]).wheel.is_some());
            frame(1.096, None, vec![]);
            let late = frame(1.112, Some(next), vec![momentum(8.)]);
            assert!(late.wheel.is_none());
            let mut start = vec![momentum(5.)];
            start.extend(projected_touch_start(1, 8, p));
            assert_eq!(frame(1.128, Some(next), start).events, [("down", pixel)]);
            // A genuine new scroll, not an orphaned tail, cancels this tap.
            let mut cancel = vec![wheel_event(20.)];
            cancel.extend(projected_touch_end(1, 8, p, p));
            let canceled = frame(1.144, Some(next), cancel);
            assert_eq!(canceled.events, [("cancel", pixel)]);
            assert_eq!(canceled.tap, Some(false));
            assert!(frame(1.160, Some(next), projected_touch_end(1, 8, p, p)).events.is_empty());
        }
    }

    #[test]
    fn m54d_mixed_orphan_momentum_does_not_join_fresh_scroll_and_cancelled_touch() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 480.));
        let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1.0 };
        let p = pos2(120., 150.);
        let momentum = |delta| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta: vec2(0.,delta), phase: TouchPhase::Move,
            modifiers: egui::Modifiers::NONE, source: egui::MouseWheelSource::Momentum,
        };
        let mut a = TestUi::default();
        let mut b = TestUi::default();
        let (mut ca,mut cb,mut wa,mut wb) = (None,None,None,None);
        let one = m44i_wheel_frame(&mut a,&mut ca,&mut wa,1.,screen,Some(surface),
            vec![Event::PointerMoved(p), momentum(160.),wheel_event(4.)]);
        let two = m44i_wheel_frame(&mut b,&mut cb,&mut wb,1.,screen,Some(surface),
            vec![Event::PointerMoved(p),wheel_event(4.)]);
        let (pa,da) = one.wheel.expect("fresh physical scroll");
        let (pb,db) = two.wheel.expect("clean scroll");
        assert_eq!(pa,pb); assert!((da-db).abs()<0.001,"old momentum cannot inflate fresh scroll {da}/{db}");

        // Host::retire_touch drops both tokens on an accepted page key
        // even when the plugin paints the exact same rectangle. Momentum
        // arriving after (not just before) a new raw sample is still old.
        ca = None; wa = None; cb = None; wb = None;
        let after = m44i_wheel_frame(&mut a,&mut ca,&mut wa,1.008,screen,Some(surface),
            vec![wheel_event(4.),momentum(160.)]);
        let clean = m44i_wheel_frame(&mut b,&mut cb,&mut wb,1.008,screen,Some(surface),
            vec![wheel_event(4.)]);
        let (pa,da)=after.wheel.unwrap(); let (pb,db)=clean.wheel.unwrap();
        assert_eq!(pa,pb); assert!((da-db).abs()<0.001,"same rect after retirement: {da}/{db}");

        // A real focus boundary retires the wheel; an old raw canceled
        // contact and its following compatibility release cannot rearm it.
        let lost=m44i_wheel_frame(&mut a,&mut ca,&mut wa,1.016,screen,Some(surface),
            vec![Event::WindowFocused(false),Event::WindowFocused(true)]);
        assert_eq!(lost.tap,Some(false));
        let mut next=vec![momentum(64.),touch(1,7,TouchPhase::Cancel,p),Event::PointerGone];
        next.extend(projected_touch_end(1,7,p,p));
        next.extend(projected_touch_start(1,8,p));
        next.extend(projected_touch_end(1,8,p,p));
        let accepted=m44i_wheel_frame(&mut a,&mut ca,&mut wa,1.032,screen,Some(surface),next);
        assert_eq!(accepted.events,[("down",[100,120]),("up",[100,120])]);
        assert_eq!(accepted.tap,Some(true));
        assert!(accepted.wheel.is_none());
    }

    #[test]
    fn m54d_only_current_trackpad_end_can_lend_a_short_momentum_continuation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 480.));
        let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.));
        let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1.0 };
        let p = pos2(120., 150.);
        let wheel = |source,phase,delta| Event::MouseWheel { source,phase,delta:vec2(0.,delta),
            unit:egui::MouseWheelUnit::Point,modifiers:Default::default() };
        use egui::MouseWheelSource::{Trackpad,Momentum};
        let mut ui=TestUi::default();let mut contact=None;let mut witness=None;
        let mut frame=|time,events| m44i_wheel_frame(&mut ui,&mut contact,&mut witness,time,screen,Some(surface),events);
        let first=frame(1.,vec![Event::PointerMoved(p),wheel(Trackpad,TouchPhase::Start,0.),wheel(Trackpad,TouchPhase::Move,20.)]);
        assert!(first.wheel.is_some());
        assert!(frame(1.016,vec![wheel(Trackpad,TouchPhase::End,0.)]).wheel.is_none());
        assert!(frame(1.032,vec![wheel(Momentum,TouchPhase::Move,5.)]).wheel.is_some());
        assert!(frame(1.048,vec![wheel(Momentum,TouchPhase::End,0.)]).wheel.is_none());
        let mut tap=vec![wheel(Momentum,TouchPhase::Move,20.)];
        tap.extend(projected_touch_start(1,10,p));tap.extend(projected_touch_end(1,10,p,p));
        let accepted=frame(1.064,tap);
        assert_eq!(accepted.events,[("down",[100,120]),("up",[100,120])]);
        assert_eq!(accepted.tap,Some(true));
        assert!(accepted.wheel.is_none());
    }


    #[test]
    fn m46f_drawer_scroll_and_same_pass_focus_change_retire_old_stroke() {
        let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.));
        let old = Surface { rect, clip: rect, cover: None, size: [400, 320], scale: 1. };
        // The drawer keeps the texture's logical bounds while painting a
        // new native overlay outside the original stroke's endpoints.
        let shifted = Surface {
            cover: Some(Rect::from_min_size(rect.min, vec2(30., 70.))),
            ..old
        };
        let p = pos2(100., 140.);
        let q = pos2(100., 169.);
        let drawer = pos2(8., 120.);
        for focus_returns in [false, true] {
            let mut ui = TestUi::default();
            let mut contact = None;
            let mut wheel = None;
            let mut frame = |time, surface, events| {
                m44i_wheel_frame(&mut ui, &mut contact, &mut wheel, time, rect, Some(surface), events)
            };
            assert_eq!(frame(1., old, projected_touch_start(8, 11, p)).events,
                [("down", [80, 110])]);
            let moved = frame(1.016, old, vec![
                touch(8, 11, TouchPhase::Move, q), Event::PointerMoved(q)
            ]);
            assert_eq!(moved.events, [("move", [80, 139])]);

            let mut events = if focus_returns {
                // Application focus is back at the end of this same pass;
                // that is not permission to finish an older stroke.
                vec![Event::WindowFocused(false), Event::WindowFocused(true)]
            } else {
                vec![Event::PointerMoved(drawer), wheel_event(36.)]
            };
            events.extend(projected_touch_end(8, 11, q, drawer));
            let current = if focus_returns { old } else { shifted };
            let retired = frame(1.032, current, events);
            assert_eq!(retired.events, [("cancel", [80, 139])]);
            assert_eq!(retired.tap, Some(false));
            assert!(retired.wheel.is_none());

            let stale = frame(1.048, current, projected_touch_end(8, 11, q, q));
            assert!(stale.events.is_empty());
            assert_ne!(stale.tap, Some(true));
            assert!(stale.wheel.is_none());

            let mut fresh = projected_touch_start(8, 12, p);
            fresh.extend(projected_touch_end(8, 12, p, p));
            let tap = frame(1.064, current, fresh);
            assert_eq!(tap.events, [("down", [80, 110]), ("up", [80, 110])]);
            assert_eq!(tap.tap, Some(true));
        }
    }

    #[test]
    fn m55k_projected_mouse_and_finger_overlap_cancels_both_owners() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800., 640.));
        for scale in [1.0, 1.42, 1.5] {
            let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.) * scale);
            let surface = Surface { rect, clip: rect, cover: None, size: [400, 320], scale };
            let a = rect.min + vec2(80.5, 90.5)*scale;
            let b = rect.min + vec2(180.5, 230.5)*scale;
            for touch_first in [false,true] {
                let mut ui = TestUi::default();
                let mut contact = None;
                let mut wheel = None;
                let start = if touch_first { projected_touch_start(7, 1, a) }
                    else { vec![Event::PointerMoved(a), button(a.x,a.y,true)] };
                let overlap = if touch_first { vec![Event::PointerMoved(b), button(b.x,b.y,true)] }
                    else { projected_touch_start(7,1,b) };
                let begin = m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,1.,screen,Some(surface),start);
                assert_eq!(begin.events,[("down",[80,90])]);
                let cancel = m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,1.016,screen,Some(surface),overlap);
                assert_eq!(cancel.events,[("cancel",[80,90])],"touch_first={touch_first}, scale={scale}");
                assert_eq!(cancel.tap,Some(false));
                assert!(contact.is_none());
                let mut lifts = vec![button(a.x,a.y,false)];
                lifts.extend(projected_touch_end(7,1,if touch_first {a}else{b},b));
                let late = m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,1.032,screen,Some(surface),lifts);
                assert!(late.events.is_empty());
                assert_eq!(late.tap,None,"stale lifts must not change a pending controller gesture");
                let mut fresh=projected_touch_start(7,2,b);
                fresh.extend(projected_touch_end(7,2,b,b));
                let next=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,1.048,screen,Some(surface),fresh);
                assert_eq!(next.events,[("down",[180,230]),("up",[180,230])]);
                assert_eq!(next.tap,Some(true));
            }
        }
    }

    #[test]
    fn m55k_two_projected_contacts_cannot_reuse_list_row_after_page_key_retirement() {
        let mut ui = TestUi::default();
        let mut contact = None;
        let mut wheel = None;
        let rect = Rect::from_min_size(pos2(20.,30.),vec2(400.,320.));
        let surface=Surface{rect,clip:rect,cover:None,size:[400,320],scale:1.};
        let a=pos2(100.,140.);let b=pos2(220.,230.);
        for device in [7,8] {
            let first=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,2.,rect,Some(surface),
                projected_touch_start(7,11,a));
            assert_eq!(first.events,[("down",[80,110])]);
            // This is a second projected primary down, not a secondary raw
            // touch with no projection (the original stock test preserves it).
            let mut overlap=projected_touch_start(device,12,b);
            overlap.extend(projected_touch_end(7,11,a,a));
            let canceled=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,2.016,rect,Some(surface),overlap);
            assert_eq!(canceled.events,[("cancel",[80,110])]);
            assert_eq!(canceled.tap,Some(false));
            assert!(contact.is_none());
            // Accepted controller page key/Back retires the actual Host
            // contact and wheel slots; same rect may be reused on another page.
            contact=None; wheel=None;
            let late=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,2.032,rect,Some(surface),
                projected_touch_end(device,12,b,b));
            assert!(late.events.is_empty());
            assert_eq!(late.tap,None,"stale lifts must not change a pending controller gesture");
            let scroll=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,2.048,rect,Some(surface),
                vec![Event::PointerMoved(b),wheel_event(24.)]);
            assert!(scroll.wheel.is_some() && scroll.tap==Some(false));
            contact=None;wheel=None;
            let mut fresh=projected_touch_start(7,13,b);
            fresh.extend(projected_touch_end(7,13,b,b));
            let tap=m44i_wheel_frame(&mut ui,&mut contact,&mut wheel,2.064,rect,Some(surface),fresh);
            assert_eq!(tap.events,[("down",[200,200]),("up",[200,200])]);
            assert_eq!(tap.tap,Some(true));
            // Fresh independent pass and time per device case.
            ui=TestUi::default();contact=None;wheel=None;
        }
    }

    #[test]
    fn m55k_pointer_held_outside_clip_cannot_lend_capture_to_overlapping_projection() {
        let mut ui=TestUi::default();
        let mut contact=None;
        let outside=pos2(5.,50.);let inside=pos2(90.,100.);
        let mut events=vec![Event::PointerMoved(outside),button(outside.x,outside.y,true)];
        events.extend(projected_touch_start(7,1,inside));
        events.extend(projected_touch_end(7,1,inside,inside));
        events.push(button(outside.x,outside.y,false));
        let out=ui.pass(&mut contact,events);
        assert!(out.events.is_empty(),"an outside held primary cannot authorize the other projection");
        assert_eq!(out.tap,Some(false));
        assert!(contact.is_none());
        let fresh=ui.pass(&mut contact,vec![button(inside.x,inside.y,true),button(inside.x,inside.y,false)]);
        assert_eq!(fresh.events,[("down",[80,90]),("up",[80,90])]);
        assert_eq!(fresh.tap,Some(true));
    }

    #[test]
    fn w53_m57l_secondary_contact_cannot_revive_a_gesture_retired_under_the_drawer_cover() {
        for scale in [1.0, 1.42, 1.5] {
            let rect = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.) * scale);
            let at = |x, y| rect.min + vec2(x, y) * scale;
            let a = at(80.5, 110.5);
            let end = at(82.5, 110.5);
            let b = at(201.5, 151.5);
            let covered = at(120.5, 110.5);
            let surface = Surface {
                rect,
                clip: rect,
                cover: Some(Rect::from_min_max(at(115., 95.), at(126., 124.))),
                size: [400, 320],
                scale,
            };
            let hit = TextureHitMap::new(surface.rect, surface.clip, surface.size)
                .unwrap()
                .excluding(surface.cover);
            assert!(rect.contains(covered) && hit.page_pixel(covered).is_none());

            let mut ui = TestUi::default();
            let mut contact = None;
            let touch_frame = |ui: &mut TestUi, contact: &mut Option<Contact>, events| {
                ui.pass_surface_dpr(contact, events, surface, Some(scale))
            };
            let first = touch_frame(&mut ui, &mut contact, projected_touch_start(1, 11, a));
            assert_eq!(first.events, [("down", [80, 110])]);

            // The unprojected second finger may land on a different control.
            // It must not own the active capture or cancel a valid tap.
            let secondary = touch_frame(
                &mut ui, &mut contact, vec![touch(1, 12, TouchPhase::Start, b),
                                           touch(1, 12, TouchPhase::Move, b)],
            );
            assert!(secondary.events.is_empty());
            assert_eq!(secondary.tap, None);
            assert!(contact.is_some());

            // The real owner crosses the native overlay, then moves back
            // within two CSS pixels before lifting. Endpoints alone would
            // look like a tap; the intermediate occlusion must stay final.
            let into_cover = touch_frame(
                &mut ui, &mut contact, vec![touch(1, 11, TouchPhase::Move, covered),
                                           Event::PointerMoved(covered)],
            );
            assert_eq!(into_cover.events, [("cancel", [80, 110])]);
            assert_eq!(into_cover.tap, Some(false));
            assert!(contact.is_none());
            let mut late = vec![touch(1, 11, TouchPhase::Move, end), Event::PointerMoved(end),
                                touch(1, 12, TouchPhase::End, b)];
            late.extend(projected_touch_end(1, 11, end, b));
            let retired = touch_frame(&mut ui, &mut contact, late);
            assert!(retired.events.is_empty());
            assert_eq!(retired.tap, None);

            // A new, fully projected primary contact at the other control
            // remains valid, even if an old unprojected terminal edge follows.
            let mut next = projected_touch_start(1, 13, b);
            next.push(touch(1, 12, TouchPhase::Cancel, b));
            next.extend(projected_touch_end(1, 13, b, end));
            let fresh = touch_frame(&mut ui, &mut contact, next);
            assert_eq!(fresh.events, [("down", [201, 151]), ("up", [201, 151])]);
            assert_eq!(fresh.tap, Some(true));
            assert!(contact.is_none());
        }
    }

}
